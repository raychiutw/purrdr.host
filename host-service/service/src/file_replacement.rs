//! 目的地已有同名項目時取代、保留兩者或略過(ADR-0031)。
//!
//! 取代:新的內容先在目的資料夾裡的隱藏項目準備好,再一次換上;檔案系統能對調就對調,不能就先把原本的改名到旁邊。
//! 做到哪裡先記在主機服務資料夾的紀錄;失敗、中途結束後再啟動與成功後的收拾都走 [`Replacement::tidy`]:還沒換上就全部還原,換上了就刪掉舊的。
//! 「換上了」要有證據(紀錄寫著,或項目的檔案編號對得上);看不到、認不出或位置被別的東西占用時什麼都不刪,紀錄留到下次。

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::atomic_file::write_atomically_with_mode;
use crate::file_scope::{FileScope, ScopeError};
use crate::files_api::{self, io_code, scope_code};
use crate::files_mutate::is_single_name;
use crate::folder_upload::{MAXIMUM_RENAME_ATTEMPTS, numbered_name};
use crate::folder_upload_policy::{NameProblem, check_file_name, is_denied_folder, is_usable_name};
use crate::host_files;
use crate::protocol::{ErrorCode, ErrorMessage, ErrorReason, FileConflictChoice, FileConflictResult};
use crate::uploads::random_base36;

const JOURNAL: &str = "file-replacements.json";
const STAGE_PREFIX: &str = ".purrdr-replace-";
const RETIRED_PREFIX: &str = ".purrdr-replaced-";
/// 選好的名稱在放上去之前被別人用掉時,最多重新選幾次。
pub(crate) const MAXIMUM_PLACEMENTS: u32 = 5;
const TIDY_TRIES: u32 = 5;
const TIDY_DELAY: Duration = Duration::from_millis(100);

/// 碰磁碟的動作;測試用它模擬不同磁碟、空間不足與中途失敗。
pub trait Disk {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    /// 改名到還沒有人用的名稱;已經有了回 `AlreadyExists`,不覆蓋。
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        rename_new(from, to)
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::copy(from, to).map(|_| ())
    }

    /// 一次對調兩個項目;檔案系統不支援回 `Unsupported`。
    fn exchange(&self, left: &Path, right: &Path) -> io::Result<()> {
        exchange(left, right)
    }

    /// 等一個項目(資料夾是裡面的全部)真的寫進磁碟。
    fn sync_tree(&self, path: &Path) -> io::Result<()> {
        sync_tree(path)
    }

    /// 等資料夾裡的改名真的寫進磁碟。
    fn sync_folder(&self, folder: &Path) -> io::Result<()> {
        sync(folder)
    }
}

pub struct RealDisk;

impl Disk for RealDisk {}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_with(from: &Path, to: &Path, flags: rustix::fs::RenameFlags) -> io::Result<()> {
    use rustix::fs::{CWD, renameat_with};
    use rustix::io::Errno;
    renameat_with(CWD, from, CWD, to, flags).map_err(|error| {
        let is_unsupported = [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&error);
        if is_unsupported { ErrorKind::Unsupported.into() } else { error.into() }
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exchange(left: &Path, right: &Path) -> io::Result<()> {
    rename_with(left, right, rustix::fs::RenameFlags::EXCHANGE)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn claim(from: &Path, to: &Path) -> io::Result<()> {
    rename_with(from, to, rustix::fs::RenameFlags::NOREPLACE)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn claim(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let path = std::path::absolute(path)?;
        let prefix = if path.as_os_str().to_string_lossy().starts_with(r"\\") { "" } else { r"\\?\" };
        Ok(prefix.encode_utf16().chain(path.as_os_str().encode_wide()).chain([0]).collect())
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY:兩個路徑都以 NUL 結尾。
    match unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn claim(_: &Path, _: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

/// 檔案系統沒有「不覆蓋的改名」時,先看有沒有再改名。
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match claim(from, to) {
        Err(error) if error.kind() == ErrorKind::Unsupported => match identity(to)? {
            Some(_) => Err(ErrorKind::AlreadyExists.into()),
            None => fs::rename(from, to),
        },
        claimed => claimed,
    }
}

/// 要放到目的地的項目。
#[derive(Clone, Copy)]
pub(crate) struct Incoming<'a> {
    /// 主機上原本的位置;上傳的沒有。
    pub source: Option<&'a Path>,
    pub is_directory: bool,
    /// 放好之後來源還在(複製)。
    pub source_stays: bool,
}

/// 目的地檢查之後要怎麼放。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    Free(PathBuf),
    KeepBoth(PathBuf),
    Replace(PathBuf),
    Skip,
}

impl Placement {
    pub fn into_parts(self) -> (Option<PathBuf>, Option<FileConflictResult>) {
        match self {
            Placement::Free(path) => (Some(path), None),
            Placement::KeepBoth(path) => (Some(path), Some(FileConflictResult::KeptBoth)),
            Placement::Replace(path) => (Some(path), Some(FileConflictResult::Replaced)),
            Placement::Skip => (None, Some(FileConflictResult::Skipped)),
        }
    }
}

/// `target` 已過範圍檢查。只看不動。
pub(crate) fn place(scope: &FileScope, incoming: Incoming<'_>, target: &Path, choice: Option<FileConflictChoice>) -> Result<Placement, ErrorCode> {
    let existing = match fs::symlink_metadata(target) {
        Ok(existing) => existing,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Placement::Free(target.to_owned())),
        Err(error) => return Err(io_code(&error)),
    };
    let is_itself = incoming.source.is_some_and(|source| is_same_entry(source, target));
    match choice {
        None | Some(FileConflictChoice::Unrecognized) => Err(ErrorCode::FilesAlreadyExists),
        Some(FileConflictChoice::Skip) => Ok(Placement::Skip),
        Some(_) if is_itself && !incoming.source_stays => Err(ErrorCode::FilesOutOfScope),
        Some(FileConflictChoice::KeepBoth) => next_free(scope, target).map(Placement::KeepBoth),
        Some(FileConflictChoice::Replace) => {
            let target = actual_path(target).map_err(|error| io_code(&error))?;
            let holds_source = |source: &Path| source.ancestors().any(|above| is_same_entry(above, &target));
            if incoming.source.is_some_and(holds_source) || scope.roots().iter().any(|root| is_same_entry(root, &target)) {
                return Err(ErrorCode::FilesOutOfScope);
            }
            scope.check_resolved(&target).map_err(|_| ErrorCode::FilesProtected)?;
            if existing.is_dir() != incoming.is_directory {
                return Err(ErrorCode::FilesKindMismatch);
            }
            if existing.is_dir() {
                files_api::scan_tree_or(scope, &target, None, ErrorCode::FilesProtected)?;
            }
            Ok(Placement::Replace(target))
        }
    }
}

fn next_free(scope: &FileScope, target: &Path) -> Result<PathBuf, ErrorCode> {
    let name = target.file_name().ok_or(ErrorCode::FilesOutOfScope)?.to_string_lossy();
    for number in 1..MAXIMUM_RENAME_ATTEMPTS {
        let candidate = target.with_file_name(numbered_name(&name, number));
        if !exists(&candidate) {
            scope.check_resolved(&candidate).map_err(scope_code)?;
            return Ok(candidate);
        }
    }
    Err(ErrorCode::FilesAlreadyExists)
}

pub(crate) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `path` 上的項目在磁碟上真正的名稱(大小寫、Windows 的短檔名與結尾的點);連結是連結本身。
pub(crate) fn actual_path(path: &Path) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(path)?.is_symlink() {
        return host_files::resolve(path).ok_or_else(|| ErrorKind::NotFound.into());
    }
    let folder = path.parent().ok_or(ErrorKind::NotFound)?;
    for entry in fs::read_dir(folder)? {
        let entry = entry?.path();
        if entry.file_name() == path.file_name() || is_same_entry(&entry, path) {
            return Ok(entry);
        }
    }
    Err(ErrorKind::NotFound.into())
}

/// 磁碟與檔案編號:改名之後不變。
#[cfg(unix)]
fn identify(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn identify(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
    };
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY:file 還開著;information 是可寫的同型別。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = u64::from(information.nFileIndexHigh) << 32 | u64::from(information.nFileIndexLow);
    Ok((u64::from(information.dwVolumeSerialNumber), index))
}

/// 沒有這個項目是 `None`;讀不到是錯誤,不當成沒有。
fn identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    match identify(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 同 [`identity`],而且所在的資料夾要在(磁碟沒有接上時整個資料夾都不見)。只給檔案編號:磁碟編號重新開機後可能不同。
fn look(path: &Path) -> io::Result<Option<u64>> {
    let found = identity(path)?;
    let folder = path.parent().ok_or(ErrorKind::NotFound)?;
    if found.is_none() && !fs::metadata(folder)?.is_dir() {
        return Err(ErrorKind::NotADirectory.into());
    }
    Ok(found.map(|(_, number)| number))
}

pub(crate) fn is_same_entry(left: &Path, right: &Path) -> bool {
    identify(left).is_ok_and(|left| identify(right).is_ok_and(|right| left == right))
}

/// 刪掉(連結只刪連結本身);回報是不是已經沒有了。
pub(crate) fn remove_any(path: &Path) -> bool {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        let _ = fs::remove_dir_all(path);
    } else if fs::remove_file(path).is_err() {
        let _ = fs::remove_dir(path);
    }
    !exists(path)
}

fn hidden_beside(path: &Path, prefix: &str) -> Result<PathBuf, ErrorCode> {
    let suffix = random_base36(16).map_err(|error| io_code(&error))?;
    Ok(path.with_file_name(format!("{prefix}{suffix}")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    /// 還在準備,或已經確定沒有換上。
    Preparing,
    /// 正要換上;`new` 是新內容的檔案編號。
    Swapping { new: u64 },
    /// 已經換上,而且寫進磁碟了。
    Swapped { new: u64 },
}

/// 一次取代的紀錄。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    target: PathBuf,
    /// 新的內容準備在這裡;對調之後放的是舊的。
    stage: PathBuf,
    /// 不能對調時,舊的先改名到這裡。
    backup: PathBuf,
    phase: Phase,
    /// 舊的檔案編號:對調之後 `stage` 就是它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old: Option<u64>,
    /// 搬移的來源。沒有 `retired` 時直接改名成 `stage`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<PathBuf>,
    /// 來源在別的磁碟:內容複製到 `stage`,來源在換上之前先改名到這裡。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired: Option<PathBuf>,
}

/// 改回原本的名稱;已經有別的東西就不動。回報 `from` 是不是已經空出來了。
fn put_back(from: &Path, to: &Path) -> io::Result<bool> {
    Ok(look(from)?.is_none() || (look(to)?.is_none() && rename_new(from, to).is_ok()))
}

fn clear(path: &Path) -> io::Result<bool> {
    Ok(look(path)?.is_none() || remove_any(path))
}

impl Record {
    fn is_ours(&self) -> bool {
        let is_named = |path: &Path, prefix: &str| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(prefix));
        let folder = self.target.parent();
        let is_beside = self.stage.parent() == folder && self.backup.parent() == folder;
        let is_retired = |path: &Path| is_named(path, RETIRED_PREFIX);
        is_beside && is_named(&self.stage, STAGE_PREFIX) && is_retired(&self.backup) && self.retired.as_deref().is_none_or(is_retired)
    }

    /// 新的還在 `stage` 就是沒換上,紀錄寫著換上了也一樣(斷電後磁碟可能回到換上之前);新的在 `target` 或 `stage` 放的是舊的就是換上了。都不是(例如磁碟沒有接上)就不知道。
    fn is_swapped(&self) -> io::Result<Option<bool>> {
        let (Phase::Swapping { new } | Phase::Swapped { new }) = self.phase else {
            return Ok(Some(false));
        };
        let staged = look(&self.stage)?;
        if staged == Some(new) {
            return Ok(Some(false));
        }
        let is_recorded = matches!(self.phase, Phase::Swapped { .. });
        let is_swapped = is_recorded || look(&self.target)? == Some(new) || (staged.is_some() && staged == self.old);
        Ok(is_swapped.then_some(true))
    }

    /// 改了名的都寫進磁碟,才可以說換上了並刪掉舊的。
    fn sync_places(&self, disk: &dyn Disk) -> io::Result<()> {
        let mut folders = [Some(&self.target), self.retired.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|path| path.parent());
        folders.try_for_each(|folder| disk.sync_folder(folder))
    }

    /// 換上了:刪掉舊的。回報是不是都刪完了。
    fn clear_old(&self) -> io::Result<bool> {
        let mut is_clear = true;
        for path in [Some(&self.stage), Some(&self.backup), self.retired.as_ref()].into_iter().flatten() {
            is_clear &= clear(path)?;
        }
        Ok(is_clear)
    }

    /// 沒有換上:原本的與來源都放回去。回報是不是都回到原位、暫存也清掉了。
    fn restore(&self) -> io::Result<bool> {
        let mut is_restored = put_back(&self.backup, &self.target)?;
        if let Some(source) = &self.source {
            let kept = self.retired.as_ref().unwrap_or(&self.stage);
            if !put_back(kept, source)? || look(source)?.is_none() {
                return Ok(false);
            }
        }
        is_restored &= clear(&self.stage)?;
        Ok(is_restored && (self.old.is_none() || look(&self.target)?.is_some()))
    }
}

/// 只看不動;讀不到當成沒有。
fn peek(state_directory: &Path) -> Vec<Record> {
    let contents = fs::read(state_directory.join(JOURNAL)).ok();
    let records: Vec<Record> = contents.and_then(|contents| serde_json::from_slice(&contents).ok()).unwrap_or_default();
    records.into_iter().filter(Record::is_ours).collect()
}

/// 還在準備、不該讓使用者看到的暫存項目;只有紀錄裡的才算。
pub(crate) struct Stages(Vec<PathBuf>);

impl Stages {
    pub fn recorded_in(state_directory: &Path) -> Self {
        Stages(peek(state_directory).into_iter().map(|record| record.stage).collect())
    }

    pub fn holds(&self, path: &Path) -> bool {
        let is_it = |stage: &PathBuf| stage.file_name() == path.file_name() && (stage == path || is_same_entry(stage, path));
        self.0.iter().any(is_it)
    }
}

/// `folder` 裡還在準備、不該讓使用者看到的暫存項目;只有紀錄裡的才算。
pub(crate) fn staged_in(state_directory: &Path, folder: &Path) -> Vec<String> {
    let stages = peek(state_directory).into_iter().map(|record| record.stage);
    stages
        .filter(|stage| stage.parent().is_some_and(|parent| parent == folder || is_same_entry(parent, folder)))
        .filter_map(|stage| Some(stage.file_name()?.to_string_lossy().into_owned()))
        .collect()
}

/// `folder` 或它裡面有還在準備的暫存項目:搬走它,紀錄就找不到暫存項目,也清不掉。
pub(crate) fn holds_stage(state_directory: &Path, folder: &Path) -> bool {
    let records = peek(state_directory);
    let waiting = records.iter().filter(|record| record.phase == Phase::Preparing && exists(&record.stage));
    let mut places = waiting.flat_map(|record| record.stage.ancestors());
    places.any(|place| is_same_entry(place, folder))
}

static JOURNAL_LOCK: Mutex<()> = Mutex::new(());

fn recorded(state_directory: &Path) -> io::Result<Vec<Record>> {
    let path = state_directory.join(JOURNAL);
    let contents = match fs::read(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        contents => contents?,
    };
    if let Ok(records) = serde_json::from_slice(&contents) {
        return Ok(records);
    }
    fs::rename(&path, path.with_extension("unreadable"))?;
    Ok(Vec::new())
}

fn edit_journal(state_directory: &Path, edit: impl FnOnce(&mut Vec<Record>)) -> io::Result<()> {
    let _guard = JOURNAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut records = recorded(state_directory)?;
    edit(&mut records);
    let path = state_directory.join(JOURNAL);
    if records.is_empty() {
        return match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    write_atomically_with_mode(&path, &serde_json::to_vec(&records)?, Some(0o600))?;
    sync(&path)?;
    sync(state_directory)
}

/// 等內容真的寫進磁碟。檔案系統沒有這項保證時(部分網路磁碟)盡力就好。
#[cfg(unix)]
fn sync(path: &Path) -> io::Result<()> {
    use rustix::io::Errno;
    let is_unsupported = |error: &io::Error| {
        let errors = [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOTTY];
        errors.iter().any(|errno| error.raw_os_error() == Some(errno.raw_os_error()))
    };
    let file = fs::File::open(path)?;
    let synced = file
        .sync_all()
        .or_else(|error| if is_unsupported(&error) { Ok(rustix::fs::fsync(&file)?) } else { Err(error) });
    synced.or_else(|error| if is_unsupported(&error) { Ok(()) } else { Err(error) })
}

/// 等內容真的寫進磁碟。Windows 的資料夾不必也不能,唯讀的檔案開不了就算了。
#[cfg(not(unix))]
fn sync(path: &Path) -> io::Result<()> {
    match fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => file.sync_all(),
        Err(_) => Ok(()),
    }
}

fn sync_tree(path: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_symlink() {
        return Ok(());
    }
    if kind.is_dir() {
        for child in fs::read_dir(path)? {
            sync_tree(&child?.path())?;
        }
    }
    sync(path)
}

/// 進行中的一次取代。
#[derive(Debug)]
pub(crate) struct Replacement {
    state_directory: PathBuf,
    record: Record,
}

impl Replacement {
    /// 記下要做的事;磁碟上還沒有任何改變。
    pub fn begin(scope: &FileScope, target: &Path, moved_from: Option<&Path>) -> Result<Self, ErrorCode> {
        let old = look(target).map_err(|error| io_code(&error))?;
        Self::note(scope, target, moved_from, old)
    }

    fn note(scope: &FileScope, target: &Path, moved_from: Option<&Path>, old: Option<u64>) -> Result<Self, ErrorCode> {
        let mut replacement = Replacement {
            state_directory: scope.state_directory().to_owned(),
            record: Record {
                target: target.to_owned(),
                stage: hidden_beside(target, STAGE_PREFIX)?,
                backup: hidden_beside(target, RETIRED_PREFIX)?,
                phase: Phase::Preparing,
                old,
                source: moved_from.map(actual_path).transpose().map_err(|error| io_code(&error))?,
                retired: None,
            },
        };
        replacement.save()?;
        Ok(replacement)
    }

    pub fn stage(&self) -> &Path {
        &self.record.stage
    }

    pub fn target(&self) -> &Path {
        &self.record.target
    }

    fn save(&mut self) -> Result<(), ErrorCode> {
        let record = self.record.clone();
        edit_journal(&self.state_directory, |records| {
            records.retain(|other| other.stage != record.stage);
            records.push(record);
        })
        .map_err(|error| io_code(&error))
    }

    /// 來源在別的磁碟,`stage` 會是複製的。
    pub fn source_is_elsewhere(&mut self) -> Result<(), ErrorCode> {
        if let Some(source) = &self.record.source {
            self.record.retired = Some(hidden_beside(source, RETIRED_PREFIX)?);
        }
        self.save()
    }

    /// 把準備好的換上;失敗後要 [`tidy`](Self::tidy)。回報有沒有取代到東西。
    pub fn put_in_place(&mut self, scope: &FileScope, disk: &dyn Disk) -> Result<bool, ErrorCode> {
        let is_renamed = self.record.source.is_some() && self.record.retired.is_none();
        if !is_renamed {
            disk.sync_tree(&self.record.stage).map_err(|error| io_code(&error))?;
        }
        let mut is_retired = false;
        for _ in 1..MAXIMUM_PLACEMENTS {
            match self.swap(scope, disk, &mut is_retired) {
                Err(ErrorCode::FilesAlreadyExists) => {}
                swapped => return swapped,
            }
        }
        self.swap(scope, disk, &mut is_retired)
    }

    /// 放到還沒有人用的名稱,不取代任何東西;`choice` 是保留兩者或略過。失敗後要 [`tidy`](Self::tidy)。回報放到哪裡;略過時是原本就在的。
    fn put_beside(&mut self, scope: &FileScope, disk: &dyn Disk, choice: FileConflictChoice) -> Result<(PathBuf, Option<FileConflictResult>), Refusal> {
        let refused = |code| (code, NOT_PUT_IN_PLACE);
        let failed = |error: io::Error| refused(io_code(&error));
        let (wanted, stage) = (self.record.target.clone(), self.record.stage.clone());
        if !exists(&stage) {
            return Err(refused(ErrorCode::FilesNotFound));
        }
        disk.sync_tree(&stage).map_err(failed)?;
        for _ in 0..MAXIMUM_PLACEMENTS {
            let (landing, conflict) = place(scope, UPLOADED_FOLDER, &wanted, Some(choice)).map_err(refused)?.into_parts();
            let Some(landing) = landing else { return Ok((wanted, conflict)) };
            files_api::scan_tree(scope, &stage, Some(&landing)).map_err(refused)?;
            check_names(&stage, &landing, EmptyFolders::MayStay)?;
            let new = look(&stage).map_err(failed)?.ok_or(refused(ErrorCode::FilesNotFound))?;
            self.record.old = None;
            self.record.target.clone_from(&landing);
            self.record.phase = Phase::Swapping { new };
            self.save().map_err(refused)?;
            match disk.rename_new(&stage, &landing) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                renamed => {
                    renamed.map_err(failed)?;
                    self.confirm(new, disk);
                    return Ok((landing, conflict));
                }
            }
        }
        Err(refused(ErrorCode::FilesAlreadyExists))
    }

    /// 原本沒有東西而途中出現了同名的,是 `FilesAlreadyExists`。
    fn swap(&mut self, scope: &FileScope, disk: &dyn Disk, is_retired: &mut bool) -> Result<bool, ErrorCode> {
        let failed = |error: io::Error| io_code(&error);
        let Record {
            target,
            stage,
            backup,
            source,
            retired,
            ..
        } = self.record.clone();
        let is_directory = fs::symlink_metadata(&stage).map_err(failed)?.is_dir();
        let existing = match fs::symlink_metadata(&target) {
            Ok(existing) => Some(existing.is_dir()),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(failed(error)),
        };
        if existing.is_some_and(|existing| existing != is_directory) {
            return Err(ErrorCode::FilesKindMismatch);
        }
        if existing == Some(true) {
            files_api::scan_tree_or(scope, &target, None, ErrorCode::FilesProtected)?;
        }
        let new = look(&stage).map_err(failed)?.ok_or(ErrorCode::FilesNotFound)?;
        self.record.old = look(&target).map_err(failed)?;
        self.record.phase = Phase::Swapping { new };
        self.save()?;
        if let (Some(source), Some(retired), false) = (&source, &retired, *is_retired) {
            disk.rename(source, retired).map_err(failed)?;
            *is_retired = true;
        }
        match existing {
            Some(true) => match disk.exchange(&stage, &target) {
                Err(error) if error.kind() == ErrorKind::Unsupported => {
                    disk.rename(&target, &backup).map_err(failed)?;
                    disk.rename(&stage, &target).map_err(failed)?;
                }
                exchanged => exchanged.map_err(failed)?,
            },
            Some(false) => disk.rename(&stage, &target).map_err(failed)?,
            None => disk.rename_new(&stage, &target).map_err(failed)?,
        }
        self.confirm(new, disk);
        Ok(existing.is_some())
    }

    /// 等換上的結果寫進磁碟再記下來;次序反過來的話,斷電後會照紀錄刪掉還沒換掉的。回報有沒有記好。
    fn confirm(&mut self, new: u64, disk: &dyn Disk) -> bool {
        if self.record.sync_places(disk).is_err() {
            return false;
        }
        self.record.phase = Phase::Swapped { new };
        let is_saved = self.save().is_ok();
        if !is_saved {
            self.record.phase = Phase::Swapping { new };
        }
        is_saved
    }

    /// 換上了就刪掉舊的,沒有就還原。檔案一時被別的程式占用會再試幾次;這次收拾不完的留在紀錄裡,下次啟動再做。
    pub fn tidy(&mut self, disk: &dyn Disk) {
        for _ in 1..TIDY_TRIES {
            if self.try_tidy(disk) {
                return;
            }
            std::thread::sleep(TIDY_DELAY);
        }
        self.try_tidy(disk);
    }

    /// 回報是不是不必再試。
    fn try_tidy(&mut self, disk: &dyn Disk) -> bool {
        let Ok(Some(is_swapped)) = self.record.is_swapped() else { return true };
        match self.record.phase {
            Phase::Swapping { new } if is_swapped => {
                if !self.confirm(new, disk) {
                    return false;
                }
            }
            Phase::Swapping { .. } | Phase::Swapped { .. } if !is_swapped => {
                self.record.phase = Phase::Preparing;
                let _ = self.save();
            }
            _ => {}
        }
        let is_done = if is_swapped { self.record.clear_old() } else { self.record.restore() }.unwrap_or(false);
        if is_done {
            let _ = edit_journal(&self.state_directory, |records| records.retain(|other| other.stage != self.record.stage));
        }
        is_done
    }
}

/// 上次結束時沒做完的取代;要在開始接受連線之前讀。
#[derive(Debug)]
pub struct Unfinished {
    state_directory: PathBuf,
    records: Vec<Record>,
}

impl Unfinished {
    pub fn under(state_directory: &Path) -> Self {
        Unfinished {
            state_directory: state_directory.to_owned(),
            records: recorded(state_directory).unwrap_or_default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn tidy(self) {
        for record in self.records.into_iter().filter(Record::is_ours) {
            let state_directory = self.state_directory.clone();
            Replacement { state_directory, record }.tidy(&RealDisk);
        }
    }
}

/// `folder.replace.*`:app 上傳的資料夾準備好之後一次換上。放掉還沒換上的,暫存資料夾就刪掉。
#[derive(Debug)]
pub(crate) struct FolderReplacement {
    replacement: Option<Replacement>,
    /// app 指定的處理;沒有指定的(較舊的 app)一律取代,最後的位置也只在換上時檢查。
    choice: Option<FileConflictChoice>,
}

/// 開始之後的結果。
pub(crate) enum Begun {
    /// 等 app 放內容;現在就有同名的時,換上時會怎麼處理。
    Waiting(Box<FolderReplacement>, Option<FileConflictResult>),
    /// 已經有同名的,略過;是那個項目的路徑。
    Skipped(PathBuf),
}

/// 沒有開始或沒有換上的原因。
pub(crate) type Refusal = (ErrorCode, &'static str);

const NOT_REPLACED: &str = "the folder was not replaced";
const NOT_PUT_IN_PLACE: &str = "the uploaded folder was not put in place";
/// 主機的系統不收這個名稱。
pub(crate) const UNUSABLE_NAME: Refusal = (ErrorCode::InvalidMessage, files_api::UNUSABLE_NAME);

/// 沒有開始或沒有換上的回答。
pub(crate) fn refusal_message(request_id: String, refusal: Refusal) -> ErrorMessage {
    let (code, message) = refusal;
    ErrorMessage {
        reason: (refusal == UNUSABLE_NAME).then_some(ErrorReason::NameNotAllowed),
        ..files_api::error_message(Some(request_id), code, message)
    }
}

const UNKNOWN_CHOICE: Refusal = (ErrorCode::InvalidMessage, "unknown on_conflict");
const NOT_ALLOWED: Refusal = (ErrorCode::DirectoryNotAllowed, "this folder is not allowed");

impl FolderReplacement {
    pub fn begin(scope: &FileScope, folder: &str, name: &str, choice: Option<FileConflictChoice>) -> Result<Begun, Refusal> {
        let folder = scope.resolve_existing(folder).map_err(|error| match error {
            ScopeError::InvalidPath => (ErrorCode::InvalidMessage, "folder must be an absolute path"),
            ScopeError::NotFound => (ErrorCode::DirectoryNotFound, "folder is not an existing folder on this host"),
            _ => NOT_ALLOWED,
        })?;
        let folder = folder.resolved;
        if !folder.is_dir() {
            return Err((ErrorCode::DirectoryNotFound, "folder is not an existing folder on this host"));
        }
        match choice {
            None => may_hold(&folder, name)?,
            Some(FileConflictChoice::Unrecognized) => return Err(UNKNOWN_CHOICE),
            Some(_) if !is_single_name(name) => return Err(NOT_A_NAME),
            Some(_) => may_be_a_folder(&folder)?,
        }
        if !is_usable_name(name, cfg!(windows)) {
            return Err(UNUSABLE_NAME);
        }
        let target = folder.join(name);
        may_be_a_folder(&target)?;
        scope.check_resolved(&target).map_err(|_| NOT_ALLOWED)?;
        let refused = |code| match code {
            ErrorCode::InvalidMessage => UNUSABLE_NAME,
            code => (code, NOT_REPLACED),
        };
        let choosing = choice.unwrap_or(FileConflictChoice::Replace);
        let (landing, conflict) = place(scope, UPLOADED_FOLDER, &target, Some(choosing)).map_err(refused)?.into_parts();
        let Some(landing) = landing else { return Ok(Begun::Skipped(target)) };
        let replacement = if choosing == FileConflictChoice::Replace {
            if choice.is_none() {
                may_hold(&folder, &landing.file_name().unwrap_or_default().to_string_lossy())?;
            }
            may_be_a_folder(&landing)?;
            Replacement::begin(scope, &landing, None)
        } else {
            Replacement::note(scope, &target, None, None)
        };
        let replacement = replacement.map_err(refused)?;
        let created = fs::create_dir(replacement.stage());
        let pending = FolderReplacement {
            replacement: Some(replacement),
            choice,
        };
        created
            .map(|()| Begun::Waiting(Box::new(pending), conflict))
            .map_err(|error| refused(io_code(&error)))
    }

    /// 暫存資料夾裡的 `path` 最後的位置;不在裡面,或 app 沒有指定同名的怎麼處理時沒有。
    pub fn landing(&self, path: &Path) -> Option<PathBuf> {
        self.choice?;
        let inside = path.strip_prefix(self.stage()).ok()?;
        Some(self.target().components().chain(inside.components()).collect())
    }

    /// 同名的怎麼處理由 app 指定:不只是取代,每次上傳資料夾都用。
    pub fn is_staging(&self) -> bool {
        self.choice.is_some()
    }

    /// 放內容的暫存資料夾。
    pub fn stage(&self) -> &Path {
        self.replacement.as_ref().expect("換上之前都在").stage()
    }

    pub fn target(&self) -> &Path {
        self.replacement.as_ref().expect("換上之前都在").target()
    }

    /// 回報換上之後的路徑,與遇到同名的時怎麼處理了;`instead` 是改用的處理。
    pub fn finish(self, scope: &FileScope, instead: Option<FileConflictChoice>) -> Result<(PathBuf, Option<FileConflictResult>), Refusal> {
        self.finish_on(scope, instead, &RealDisk)
    }

    fn finish_on(mut self, scope: &FileScope, instead: Option<FileConflictChoice>, disk: &dyn Disk) -> Result<(PathBuf, Option<FileConflictResult>), Refusal> {
        let mut replacement = self.replacement.take().expect("換上之前都在");
        let choice = self.choice.map(|choice| instead.unwrap_or(choice));
        let landed = match choice {
            Some(FileConflictChoice::Unrecognized) => Err(UNKNOWN_CHOICE),
            Some(choice @ (FileConflictChoice::KeepBoth | FileConflictChoice::Skip)) => replacement.put_beside(scope, disk, choice),
            None | Some(FileConflictChoice::Replace) => {
                let empty = if choice.is_some() { EmptyFolders::MayStay } else { EmptyFolders::Checked };
                check_uploaded(scope, &replacement, empty)
                    .and_then(|()| replacement.put_in_place(scope, disk).map_err(|code| (code, NOT_REPLACED)))
                    .map(|replaced| (replacement.target().to_owned(), replaced.then_some(FileConflictResult::Replaced)))
            }
        };
        replacement.tidy(disk);
        landed
    }
}

impl Drop for FolderReplacement {
    fn drop(&mut self) {
        if let Some(mut replacement) = self.replacement.take() {
            std::thread::spawn(move || replacement.tidy(&RealDisk));
        }
    }
}

const UPLOADED_FOLDER: Incoming<'static> = Incoming {
    source: None,
    is_directory: true,
    source_stays: false,
};

const NOT_A_NAME: Refusal = (ErrorCode::InvalidMessage, "name must be a plain name without path separators or ..");

fn may_be_a_folder(path: &Path) -> Result<(), Refusal> {
    if is_denied_folder(&path.to_string_lossy(), cfg!(windows)) {
        return Err(NOT_ALLOWED);
    }
    Ok(())
}

/// 可以把一個檔案上傳到暫存資料夾裡,而它最後的位置是 `folder` 裡的 `name`。
pub(crate) fn may_land(scope: &FileScope, folder: &Path, name: &str) -> Result<(), Refusal> {
    may_hold(folder, name)?;
    scope.check_resolved(&folder.join(name)).map_err(|_| NOT_ALLOWED)
}

fn may_hold(folder: &Path, name: &str) -> Result<(), Refusal> {
    may_be_a_folder(folder)?;
    check_file_name(&folder.to_string_lossy(), name, cfg!(windows)).map_err(|problem| match problem {
        NameProblem::Unusable => UNUSABLE_NAME,
        NameProblem::Invalid => NOT_A_NAME,
        NameProblem::Sensitive => NOT_ALLOWED,
    })
}

/// 不能放檔案的資料夾(例如 `.git/hooks`)是空的時候。
#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyFolders {
    Checked,
    MayStay,
}

fn check_uploaded(scope: &FileScope, replacement: &Replacement, empty: EmptyFolders) -> Result<(), Refusal> {
    let (stage, target) = (replacement.stage(), replacement.target());
    let refused = |code| (code, NOT_REPLACED);
    if !exists(stage) {
        return Err(refused(ErrorCode::FilesNotFound));
    }
    place(scope, UPLOADED_FOLDER, target, Some(FileConflictChoice::Replace)).map_err(refused)?;
    files_api::scan_tree(scope, stage, Some(target)).map_err(refused)?;
    check_names(stage, target, empty)
}

/// 上傳時檢查的是暫存資料夾底下的位置,換上之後的位置也要是能上傳的。
fn check_names(uploaded: &Path, landing: &Path, empty: EmptyFolders) -> Result<(), Refusal> {
    let unreadable = |error: io::Error| (io_code(&error), NOT_REPLACED);
    for child in fs::read_dir(uploaded).map_err(unreadable)? {
        let child = child.map_err(unreadable)?;
        let lands = landing.join(child.file_name());
        if child.file_type().map_err(unreadable)?.is_dir() {
            if empty == EmptyFolders::Checked {
                may_be_a_folder(&lands)?;
            }
            check_names(&child.path(), &lands, empty)?;
        } else {
            may_hold(landing, &child.file_name().to_string_lossy())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 選好的名稱在放上去的前一刻被別人用掉。
    struct Taken(std::cell::Cell<bool>);
    impl Disk for Taken {
        fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
            if !self.0.replace(true) {
                fs::write(to, "theirs")?;
            }
            RealDisk.rename_new(from, to)
        }
    }

    #[test]
    fn a_folder_never_lands_on_a_name_taken_at_the_last_moment() {
        for (choice, landed, result) in [
            (FileConflictChoice::KeepBoth, "docs (1)", FileConflictResult::KeptBoth),
            (FileConflictChoice::Skip, "docs", FileConflictResult::Skipped),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let home = host_files::resolve(directory.path()).unwrap();
            let (state, folder) = (home.join("state"), home.join("work"));
            fs::create_dir(&state).unwrap();
            fs::create_dir(&folder).unwrap();
            let scope = FileScope::new(vec![folder.clone()], &state);
            let Ok(Begun::Waiting(pending, None)) = FolderReplacement::begin(&scope, &folder.to_string_lossy(), "docs", Some(choice)) else {
                panic!("沒有開始");
            };
            fs::write(pending.stage().join("new.txt"), "new").unwrap();

            let finished = pending.finish_on(&scope, None, &Taken(std::cell::Cell::new(false)));

            assert_eq!(finished, Ok((folder.join(landed), Some(result))));
            assert_eq!(fs::read_to_string(folder.join("docs")).unwrap(), "theirs");
            let mut left: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
            left.sort();
            let expected: &[&str] = if choice == FileConflictChoice::Skip {
                &["docs"]
            } else {
                &["docs", "docs (1)"]
            };
            assert_eq!(left, expected);
        }
    }
}

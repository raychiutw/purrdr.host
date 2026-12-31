//! 在允許的根目錄裡瀏覽與整理檔案(主機檔案管理)。範圍與看不到的項目都由主機決定;和主機取檔([`crate::files`])是兩種權限。

use std::time::Duration;

use purrdr_protocol::{
    self as protocol, ClientMessage, ErrorCode, FileConflictChoice, FileConflictResult, FilesCopy, FilesDelete, FilesItemResult, FilesList, FilesMkdir,
    FilesMove, FilesRename, FilesRoots, ServerMessage,
};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::folders::child;
use crate::host::{Host, REQUEST_TIMEOUT};
use crate::local_files::is_plain_name;

/// 搬移、複製與刪除整個資料夾的上限。
pub(crate) const BATCH_TIMEOUT: Duration = Duration::from_secs(600);
const COUNT_TIMEOUT: Duration = Duration::from_secs(60);

/// 允許的根目錄與上限;只能在主機上改。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AllowedRoots {
    /// 使用者在主機上全部移除時是空的。
    pub roots: Vec<AllowedRoot>,
    /// 在主機上加一個根目錄的指令範例,可以原樣顯示與拷貝。
    pub add_command: String,
    /// 文字檔最多幾 bytes 才能讀寫。
    pub text_limit: u64,
    /// 主機最多傳幾 bytes 的檔案。
    pub file_limit: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AllowedRoot {
    /// 完整路徑。
    pub path: String,
    /// 主機使用者的家目錄,不是另外加的。
    pub is_default: bool,
}

/// 一個資料夾裡的項目,資料夾與檔案混在一起,依名稱排序、不分大小寫。主機不讓看的不在。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FolderContents {
    /// 完整路徑。
    pub path: String,
    pub entries: Vec<FileEntry>,
    /// 還有下一頁;用 [`Connection::more_folder_contents`](crate::Connection::more_folder_contents) 讀。
    pub more: Option<MoreFolderContents>,
}

/// 下一頁從哪裡開始。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoreFolderContents {
    path: String,
    cursor: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileEntry {
    /// 一行,已去掉控制字元。
    pub name: String,
    /// 完整路徑。
    pub path: String,
    pub is_folder: bool,
    /// 幾 bytes;資料夾是空的。
    pub size: Option<u64>,
    /// 1970 年起的毫秒;主機讀不到時是空的。
    pub modified_at: Option<i64>,
    /// 這是連結,其他欄位說的是它指到的東西;改名、搬移與刪除的是連結本身。
    pub is_link: bool,
}

/// 一次處理好幾個時,其中一個的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ItemOutcome<T> {
    /// 要求時給的完整路徑。
    pub path: String,
    /// [`Error::HostBusy`] 是主機沒說的其他原因。
    pub result: Result<T, Error>,
    /// 沒有刪完時已經刪掉的,都是 0 是什麼都沒刪;再刪一次會接著刪。主機數不出來或太舊時是空的,只有刪除會有。
    pub deleted: Option<FileCount>,
    /// 沒有刪完時還留著的,其他同 `deleted`;裡面有主機保護的檔案時主機不數。都是 0 是裡面清空了,只剩資料夾自己。
    pub remaining: Option<FileCount>,
}

/// 目的地已經有同名的項目時怎麼處理。沒有指定時照主機原本的規則:搬移、複製與改名不做,上傳加編號,都不覆蓋。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameName {
    /// 新的完整準備好才一次換掉原本的,失敗時原本的還在。資料夾整個換掉,不合併;檔案與資料夾不互相取代([`Error::DifferentKind`])。
    Replace,
    /// 原本的不動,新的加上編號。
    KeepBoth,
    /// 這一個不做。
    Skip,
}

impl SameName {
    pub(crate) fn asked(self) -> FileConflictChoice {
        match self {
            SameName::Replace => FileConflictChoice::Replace,
            SameName::KeepBoth => FileConflictChoice::KeepBoth,
            SameName::Skip => FileConflictChoice::Skip,
        }
    }
}

/// 遇到同名的項目時,最後怎麼處理了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SameNameOutcome {
    Replaced,
    /// 兩個都在,新的名稱加了編號。
    KeptBoth,
    /// 什麼都沒做。
    Skipped,
    /// 要取代的資料夾裡有沒傳成的,所以沒有換上,原本的還在;原因在 [`Transferred::skipped`](crate::Transferred::skipped)。
    NotReplaced,
}

impl SameNameOutcome {
    /// 不認得的當成結果不明。
    pub(crate) fn of(result: Option<FileConflictResult>) -> Result<Option<Self>, Error> {
        Ok(match result {
            None => None,
            Some(FileConflictResult::Replaced) => Some(SameNameOutcome::Replaced),
            Some(FileConflictResult::KeptBoth) => Some(SameNameOutcome::KeptBoth),
            Some(FileConflictResult::Skipped) => Some(SameNameOutcome::Skipped),
            Some(FileConflictResult::Unrecognized) => return Err(Error::OutcomeUnknown),
        })
    }
}

/// 搬移、複製或改名之後的一個項目。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Placed {
    /// 現在的完整路徑;略過時是原來的。
    pub path: String,
    /// 沒有遇到同名的時是空的。
    pub same_name: Option<SameNameOutcome>,
}

/// 一個項目裡有多少,包括它自己是檔案的時候。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileCount {
    pub files: u64,
    /// 不含這個資料夾自己。
    pub folders: u64,
}

pub(crate) async fn roots(host: &Host) -> Result<AllowedRoots, Error> {
    let ask = |request_id| ClientMessage::FilesRoots(FilesRoots { request_id });
    let ServerMessage::FilesRootsResult(allowed) = host.read(Capability::FileManagement, Error::HostTooOld, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let root = |root: protocol::FilesRoot| AllowedRoot {
        path: root.path,
        is_default: root.is_default,
    };
    Ok(AllowedRoots {
        roots: allowed.roots.into_iter().map(root).collect(),
        add_command: printable(&allowed.add_command_example),
        text_limit: count(allowed.limits.text_maximum_bytes),
        file_limit: count(allowed.limits.file_maximum_bytes),
    })
}

pub(crate) async fn first(host: &Host, folder: &str) -> Result<FolderContents, Error> {
    page(host, folder, None).await
}

pub(crate) async fn more(host: &Host, from: &MoreFolderContents) -> Result<FolderContents, Error> {
    page(host, &from.path, Some(from.cursor.clone())).await
}

/// 一頁主機原樣的項目,與下一頁從哪裡開始。
pub(crate) async fn entries(host: &Host, folder: &str, cursor: Option<String>) -> Result<(Vec<protocol::DirectoryEntry>, Option<String>), Error> {
    let ask = |request_id| {
        ClientMessage::FilesList(FilesList {
            request_id,
            path: folder.to_owned(),
            cursor,
            limit: None,
        })
    };
    let ServerMessage::FilesListResult(listed) = host.read(Capability::FileManagement, Error::InvalidFolder, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    Ok((listed.entries, listed.next_cursor))
}

async fn page(host: &Host, folder: &str, cursor: Option<String>) -> Result<FolderContents, Error> {
    let (listed, next) = entries(host, folder, cursor).await?;
    let entry = |entry: protocol::DirectoryEntry| FileEntry {
        path: child(folder, &entry.name),
        name: printable(&entry.name),
        is_folder: entry.is_directory,
        size: entry.size.map(count),
        modified_at: entry.modified_at,
        is_link: entry.is_symlink == Some(true),
    };
    Ok(FolderContents {
        path: folder.to_owned(),
        entries: listed.into_iter().map(entry).collect(),
        more: next.map(|cursor| MoreFolderContents {
            path: folder.to_owned(),
            cursor,
        }),
    })
}

pub(crate) async fn create_folder(host: &Host, folder: &str, name: &str) -> Result<String, Error> {
    let path = child(folder, one_name(name)?);
    let ask = |request_id| ClientMessage::FilesMkdir(FilesMkdir { request_id, path });
    match host.change(Capability::FileManagement, REQUEST_TIMEOUT, Error::InvalidFolder, ask).await? {
        ServerMessage::FilesMkdirResult(made) => Ok(made.path),
        _ => Err(Error::OutcomeUnknown),
    }
}

/// 主機不認得指定的處理時會照原本的規則做,所以先看它有沒有這項能力。
pub(crate) fn may_choose(host: &Host, same_name: Option<SameName>) -> Result<(), Error> {
    if same_name.is_none() {
        return Ok(());
    }
    host.may_write()?;
    host.require(Capability::SameNameChoices)
}

pub(crate) async fn rename(host: &Host, path: &str, name: &str, same_name: Option<SameName>) -> Result<Placed, Error> {
    may_choose(host, same_name)?;
    let on_conflict = same_name.map(SameName::asked);
    let new_name = one_name(name)?.to_owned();
    let path = path.to_owned();
    let ask = |request_id| {
        ClientMessage::FilesRename(FilesRename {
            request_id,
            path,
            new_name,
            on_conflict,
        })
    };
    match host.change(Capability::FileManagement, REQUEST_TIMEOUT, Error::InvalidFolder, ask).await? {
        ServerMessage::FilesRenameResult(renamed) => Ok(Placed {
            path: renamed.new_path,
            same_name: SameNameOutcome::of(renamed.conflict)?,
        }),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn move_to(host: &Host, paths: &[String], folder: &str, same_name: Option<SameName>) -> Result<Vec<ItemOutcome<Placed>>, Error> {
    may_choose(host, same_name)?;
    let on_conflict = same_name.map(SameName::asked);
    let ask = |request_id| {
        ClientMessage::FilesMove(FilesMove {
            request_id,
            paths: paths.to_vec(),
            destination_directory: folder.to_owned(),
            on_conflict,
        })
    };
    match host.change(Capability::FileManagement, BATCH_TIMEOUT, Error::InvalidFolder, ask).await? {
        ServerMessage::FilesMoveResult(moved) => Ok(each(paths, moved.results, Error::OutcomeUnknown, placed)),
        _ => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn copy_to(host: &Host, paths: &[String], folder: &str, same_name: Option<SameName>) -> Result<Vec<ItemOutcome<Placed>>, Error> {
    may_choose(host, same_name)?;
    let on_conflict = same_name.map(SameName::asked);
    let ask = |request_id| {
        ClientMessage::FilesCopy(FilesCopy {
            request_id,
            paths: paths.to_vec(),
            destination_directory: folder.to_owned(),
            on_conflict,
        })
    };
    match host.change(Capability::FileManagement, BATCH_TIMEOUT, Error::InvalidFolder, ask).await? {
        ServerMessage::FilesCopyResult(copied) => Ok(each(paths, copied.results, Error::OutcomeUnknown, placed)),
        _ => Err(Error::OutcomeUnknown),
    }
}

fn placed(item: FilesItemResult) -> Option<Placed> {
    let same_name = SameNameOutcome::of(item.conflict).ok()?;
    let path = match same_name {
        Some(SameNameOutcome::Skipped) => item.path,
        _ => item.destination_path?,
    };
    Some(Placed { path, same_name })
}

pub(crate) async fn delete(host: &Host, paths: &[String]) -> Result<Vec<ItemOutcome<()>>, Error> {
    let results = ask_to_delete(host, paths, BATCH_TIMEOUT, None).await?;
    Ok(each(paths, results, Error::OutcomeUnknown, |_| Some(())))
}

pub(crate) async fn count_inside(host: &Host, paths: &[String]) -> Result<Vec<ItemOutcome<FileCount>>, Error> {
    let counted = ask_to_delete(host, paths, COUNT_TIMEOUT, Some(true)).await;
    let results = counted.map_err(|reason| if reason == Error::OutcomeUnknown { Error::NotCounted } else { reason })?;
    let inside = |item: FilesItemResult| {
        Some(FileCount {
            files: count(item.files?),
            folders: count(item.directories?),
        })
    };
    Ok(each(paths, results, Error::NotCounted, inside))
}

async fn ask_to_delete(host: &Host, paths: &[String], limit: Duration, dry_run: Option<bool>) -> Result<Vec<FilesItemResult>, Error> {
    let paths = paths.to_vec();
    let ask = |request_id| ClientMessage::FilesDelete(FilesDelete { request_id, paths, dry_run });
    match host.change(Capability::FileManagement, limit, Error::InvalidFolder, ask).await? {
        ServerMessage::FilesDeleteResult(deleted) => Ok(deleted.results),
        _ => Err(Error::OutcomeUnknown),
    }
}

/// 照要求的順序,每個路徑一個結果;主機沒說清楚的是 `unclear`。
fn each<T>(paths: &[String], results: Vec<FilesItemResult>, unclear: Error, found: impl Fn(FilesItemResult) -> Option<T>) -> Vec<ItemOutcome<T>> {
    let mut results = results.into_iter();
    let outcome = |path: &String| {
        let item = results.next().filter(|item| item.path == *path);
        let told = |inside: Option<&protocol::FilesCount>| {
            inside.map(|inside| FileCount {
                files: count(inside.files),
                folders: count(inside.directories),
            })
        };
        let deleted = told(item.as_ref().and_then(|item| item.deleted.as_ref()));
        let remaining = told(item.as_ref().and_then(|item| item.remaining.as_ref()));
        let result = match item {
            Some(item) if item.ok => found(item).ok_or(unclear),
            Some(item) => Err(Error::told(item.error_reason).or_else(|| item.error_code.and_then(reason)).unwrap_or(unclear)),
            None => Err(unclear),
        };
        ItemOutcome {
            path: path.clone(),
            result,
            deleted,
            remaining,
        }
    };
    paths.iter().map(outcome).collect()
}

fn reason(code: ErrorCode) -> Option<Error> {
    match code {
        ErrorCode::InvalidMessage => Some(Error::InvalidFolder),
        ErrorCode::InternalError => Some(Error::HostBusy),
        code => Error::of_file_management(code),
    }
}

/// 只有一個名稱,不含路徑。
fn one_name(name: &str) -> Result<&str, Error> {
    if is_plain_name(name) { Ok(name) } else { Err(Error::InvalidName) }
}

fn count(number: i64) -> u64 {
    u64::try_from(number).unwrap_or_default()
}

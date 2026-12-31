//! 資料夾上傳(raychiutw/purrdr.host#174):把 app 給的檔案寫進使用者選的任意資料夾。
//!
//! 與 `uploads`(只寫系統暫存目錄、檔名由主機產生)不同:位置與檔名都由 app 決定，所以這裡是安全邊界。
//! 順序:大小 → 資料夾是乾淨的絕對路徑 → 檔名 → 先比對請求的路徑、解析 symlink 後再比對一次(存取規則在
//! `folder_upload_policy`)→ 開啟**解析後**的資料夾(`folder_directory`:不跟隨任何一層 symlink、必須是驗證過的那一個)，
//! 以開到的 handle 實際所在的路徑再比對一次 → 在這個資料夾建隱藏暫存檔。之後的寫入全部落在這個 handle 指的資料夾
//! (Unix 以 dirfd 相對操作;Windows 持有不允許刪除／改名的 handle),檢查之後資料夾才被換掉也寫不到別處。
//! 收滿後再確認資料夾沒被換掉,gzip 解壓(超過宣告大小就中止)，以硬連結(不覆蓋)取得最終檔名、同名時改名 `name (1).ext`
//! (請求指定取代或略過時照指定的),
//! 最後刪暫存檔;失敗或連線結束時暫存檔一律刪除。

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use crate::file_replacement::{MAXIMUM_PLACEMENTS, actual_path};
use crate::folder_directory::{Directory, same_path};
use crate::folder_upload_policy::{NameProblem, check_file_name, is_denied_folder};
use crate::host_files;
use crate::protocol::{FileConflictChoice, FileConflictResult, FolderUploadEncoding, MAXIMUM_FILE_CHUNK};
use crate::uploads::random_base36;

/// 一個檔案最多幾 bytes(傳輸與解壓後都是):和直接連線時下載的上限相同。內容分塊寫進磁碟,不整個放進記憶體。
const MAXIMUM_SIZE: u64 = 200 << 20;

/// 同一個名稱最多試幾個編號。
pub(crate) const MAXIMUM_RENAME_ATTEMPTS: u32 = 10_000;

/// 資料夾在檢查與開啟之間、或上傳途中被換掉。
const FOLDER_CHANGED: &str = "the folder changed during the upload";

/// 資料夾上傳失敗的原因。
#[derive(Debug)]
pub(crate) enum FolderUploadFailure {
    /// 超過 [`MAXIMUM_SIZE`] 或 `x-maximum-file-chunk`(傳輸或解壓後)。
    TooLarge(String),
    /// 參數不合格、offset 不連續、gzip 損壞或內容與宣告的大小不符。
    Invalid(String),
    /// 主機不收這個檔名。
    UnusableName,
    /// 資料夾不存在或不是資料夾(不自動建立)。
    NotFound,
    /// 存取規則不允許(系統目錄、排除清單、敏感位置、敏感檔名,或資料夾在上傳途中被換掉)。
    NotAllowed(&'static str),
    /// 要取代的同名項目是資料夾。
    KindMismatch,
    Storage(io::Error),
}

impl FolderUploadFailure {
    /// 稽核紀錄的 result。
    pub fn audit_result(&self) -> &'static str {
        match self {
            FolderUploadFailure::TooLarge(_) => "too_large",
            FolderUploadFailure::Invalid(_) | FolderUploadFailure::UnusableName => "invalid",
            FolderUploadFailure::NotFound => "not_found",
            FolderUploadFailure::NotAllowed(_) => "denied",
            FolderUploadFailure::KindMismatch => "files_kind_mismatch",
            FolderUploadFailure::Storage(_) => "failed",
        }
    }
}

/// 一個分塊寫入後的狀態。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FolderChunkOutcome {
    Partial {
        received: u64,
    },
    Stored {
        received: u64,
        path: PathBuf,
        renamed: bool,
        conflict: Option<FileConflictResult>,
    },
    /// 上傳途中出現了同名項目而且要略過,內容丟掉了。
    Skipped {
        received: u64,
    },
}

/// 存成的檔案。
#[derive(Debug)]
struct Stored {
    name: String,
    renamed: bool,
    conflict: Option<FileConflictResult>,
}

/// 一次上傳的宣告。
#[derive(Debug)]
pub(crate) struct FolderUploadRequest<'a> {
    pub folder: &'a str,
    pub name: &'a str,
    /// 內容大小(解壓後)。
    pub size: u64,
    /// 傳輸大小;gzip 時是壓縮後的。
    pub transfer_size: u64,
    pub encoding: FolderUploadEncoding,
    /// 沒帶與 `KeepBoth` 都是改名。
    pub on_conflict: Option<FileConflictChoice>,
}

/// 進行中的上傳;drop 時還沒存成正式檔就刪掉暫存檔。
#[derive(Debug)]
pub(crate) struct PendingFolderUpload {
    /// 解析 symlink 之後、驗證過的資料夾路徑。
    folder: PathBuf,
    /// 開始時開啟的資料夾;所有寫入都落在它指的資料夾。
    directory: Directory,
    name: String,
    size: u64,
    transfer_size: u64,
    encoding: FolderUploadEncoding,
    on_conflict: Option<FileConflictChoice>,
    state_directory: PathBuf,
    /// 暫存檔在 `directory` 裡的檔名。
    temporary: String,
    file: Option<File>,
    received: u64,
}

/// `begin` 的階段;測試在這些點模擬攻擊者搶在中間換掉資料夾。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BeginStage {
    /// 存取規則都檢查過、還沒開啟資料夾。
    Validated,
    /// 已開啟資料夾、還沒以開啟的 handle 重新驗證。
    Opened,
}

fn windows() -> bool {
    cfg!(windows)
}

/// 資料夾(請求的或解析後的)是否不能寫入:存取規則加上主機服務資料夾。
fn is_forbidden(folder: &Path, state_directory: &Path) -> bool {
    is_denied_folder(&folder.to_string_lossy(), windows()) || host_files::is_under_or_same(folder, state_directory)
}

fn name_failure(problem: NameProblem) -> FolderUploadFailure {
    match problem {
        NameProblem::Unusable => FolderUploadFailure::UnusableName,
        NameProblem::Invalid => FolderUploadFailure::Invalid("name must be a plain file name without path separators or ..".to_owned()),
        NameProblem::Sensitive => FolderUploadFailure::NotAllowed("this file name is not allowed"),
    }
}

fn temporary_name() -> Result<String, FolderUploadFailure> {
    Ok(format!(".purrdr-upload.{}", random_base36(16).map_err(FolderUploadFailure::Storage)?))
}

impl PendingFolderUpload {
    /// 開始一次上傳:檢查全部規則，通過才在目標資料夾建暫存檔;沒通過什麼都不寫。
    pub fn begin(request: &FolderUploadRequest<'_>, state_directory: &Path) -> Result<PendingFolderUpload, FolderUploadFailure> {
        Self::begin_observed(request, state_directory, |_| {})
    }

    fn begin_observed(
        request: &FolderUploadRequest<'_>,
        state_directory: &Path,
        mut observe: impl FnMut(BeginStage),
    ) -> Result<PendingFolderUpload, FolderUploadFailure> {
        if request.size > MAXIMUM_SIZE {
            return Err(FolderUploadFailure::TooLarge(format!("file is larger than {MAXIMUM_SIZE} bytes")));
        }
        if request.transfer_size > MAXIMUM_SIZE {
            return Err(FolderUploadFailure::TooLarge(format!("transfer is larger than {MAXIMUM_SIZE} bytes")));
        }
        match request.encoding {
            FolderUploadEncoding::Identity if request.transfer_size != request.size => {
                return Err(FolderUploadFailure::Invalid("transfer_size must equal size without compression".to_owned()));
            }
            FolderUploadEncoding::Unrecognized => return Err(FolderUploadFailure::Invalid("unsupported encoding".to_owned())),
            _ => {}
        }
        if !host_files::is_plain_absolute(request.folder) {
            return Err(FolderUploadFailure::Invalid(
                "folder must be an absolute path without . or .. segments".to_owned(),
            ));
        }
        check_file_name(request.folder, request.name, windows()).map_err(name_failure)?;
        let state = host_files::resolve(state_directory).unwrap_or_else(|| state_directory.to_owned());
        let requested = Path::new(request.folder);
        if is_forbidden(requested, &state) {
            return Err(FolderUploadFailure::NotAllowed("this folder is not allowed"));
        }
        let folder = host_files::resolve(requested).ok_or(FolderUploadFailure::NotFound)?;
        let validated = std::fs::metadata(&folder)
            .ok()
            .filter(std::fs::Metadata::is_dir)
            .ok_or(FolderUploadFailure::NotFound)?;
        if is_forbidden(&folder, &state) {
            return Err(FolderUploadFailure::NotAllowed("this folder is not allowed"));
        }
        check_file_name(&folder.to_string_lossy(), request.name, windows()).map_err(name_failure)?;
        observe(BeginStage::Validated);
        // 解析與開啟之間資料夾(或上層)可能被換掉:開啟時不跟隨任何 symlink,且必須是剛才驗證的那一個。
        let directory = Directory::open(&folder, &validated).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => FolderUploadFailure::NotFound,
            _ => FolderUploadFailure::NotAllowed(FOLDER_CHANGED),
        })?;
        observe(BeginStage::Opened);
        // 以開到的 handle 實際所在的路徑再比對一次規則。
        if !directory
            .current_path()
            .is_some_and(|actual| same_path(&actual, &folder) && !is_forbidden(&actual, &state))
        {
            return Err(FolderUploadFailure::NotAllowed(FOLDER_CHANGED));
        }
        let temporary = temporary_name()?;
        let file = directory.create_new(&temporary).map_err(FolderUploadFailure::Storage)?;
        Ok(PendingFolderUpload {
            folder,
            directory,
            name: request.name.to_owned(),
            size: request.size,
            transfer_size: request.transfer_size,
            encoding: request.encoding,
            on_conflict: request.on_conflict,
            state_directory: state,
            temporary,
            file: Some(file),
            received: 0,
        })
    }

    /// 先看同名的項目:`true` 是要略過,不必傳了;不能取代就拒絕。放掉就刪掉暫存檔。
    pub fn check_same_name(&self) -> Result<bool, FolderUploadFailure> {
        match self.on_conflict {
            Some(FileConflictChoice::Replace) => self.to_replace().map(|_| false),
            Some(FileConflictChoice::Skip) => Ok(self.directory.is_directory(&self.name).map_err(FolderUploadFailure::Storage)?.is_some()),
            _ => Ok(false),
        }
    }

    /// 要取代的檔案在磁碟上真正的名稱(大小寫、Windows 的短檔名);沒有同名的是 `None`。真正的名稱也要是能上傳的。
    fn to_replace(&self) -> Result<Option<String>, FolderUploadFailure> {
        match self.directory.is_directory(&self.name).map_err(FolderUploadFailure::Storage)? {
            None => Ok(None),
            Some(true) => Err(FolderUploadFailure::KindMismatch),
            Some(false) => {
                let folder = self.allowed_current_folder().ok_or(FolderUploadFailure::NotAllowed(FOLDER_CHANGED))?;
                let actual = actual_path(&folder.join(&self.name)).map_err(FolderUploadFailure::Storage)?;
                let name = actual.file_name().unwrap_or_default().to_string_lossy().into_owned();
                check_file_name(&folder.to_string_lossy(), &name, windows()).map_err(name_failure)?;
                Ok(Some(name))
            }
        }
    }

    /// 解析過的目標資料夾。
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// 目標資料夾(稽核用)。
    pub fn folder_display(&self) -> String {
        self.folder.to_string_lossy().into_owned()
    }

    /// 宣告的內容大小(稽核用)。
    pub fn size(&self) -> u64 {
        self.size
    }

    /// 依序寫入一塊;收滿傳輸大小時檢查、解壓並存成正式檔。
    pub fn append(&mut self, offset: u64, bytes: &[u8]) -> Result<FolderChunkOutcome, FolderUploadFailure> {
        self.append_observed(offset, bytes, || {})
    }

    /// `after_check`:收滿後的檢查通過之後、寫出正式檔之前(測試模擬攻擊者搶在這時換掉資料夾)。
    fn append_observed(&mut self, offset: u64, bytes: &[u8], after_check: impl FnOnce()) -> Result<FolderChunkOutcome, FolderUploadFailure> {
        if bytes.len() as u64 > MAXIMUM_FILE_CHUNK {
            return Err(FolderUploadFailure::TooLarge(format!("chunk is larger than {MAXIMUM_FILE_CHUNK} bytes")));
        }
        if offset != self.received {
            return Err(FolderUploadFailure::Invalid("offset does not match the bytes received so far".to_owned()));
        }
        if self.received + bytes.len() as u64 > self.transfer_size {
            return Err(FolderUploadFailure::Invalid("chunk goes past the declared transfer_size".to_owned()));
        }
        let file = self.file.as_mut().expect("上傳完成後不再寫入");
        file.write_all(bytes).map_err(FolderUploadFailure::Storage)?;
        self.received += bytes.len() as u64;
        if self.received < self.transfer_size {
            return Ok(FolderChunkOutcome::Partial { received: self.received });
        }
        file.sync_all().map_err(FolderUploadFailure::Storage)?;
        self.file = None;
        let received = self.received;
        Ok(match self.store(after_check)? {
            Some((path, stored)) => FolderChunkOutcome::Stored {
                received,
                path,
                renamed: stored.renamed,
                conflict: stored.conflict,
            },
            None => FolderChunkOutcome::Skipped { received },
        })
    }

    /// 開著的資料夾現在實際的路徑，仍通過規則才回。
    fn allowed_current_folder(&self) -> Option<PathBuf> {
        self.directory.current_path().filter(|actual| !is_forbidden(actual, &self.state_directory))
    }

    /// 收滿之後:確認資料夾沒被換掉、解壓、取得最終檔名。任何失敗都刪掉暫存檔(含解壓產生的)。略過時是 `None`。
    fn store(&self, after_check: impl FnOnce()) -> Result<Option<(PathBuf, Stored)>, FolderUploadFailure> {
        // 開始之後資料夾(或它的上層)可能被換成 symlink:解析後的路徑與開著的資料夾都必須還是自己，而且仍通過規則。
        // 這只是提早回報;真正的保證是下面全部落在開著的資料夾，這之後才被換掉也寫不到別處。
        let unchanged = host_files::resolve(&self.folder).as_deref() == Some(self.folder.as_path())
            && self.allowed_current_folder().is_some_and(|actual| same_path(&actual, &self.folder));
        if !unchanged {
            let _ = self.directory.remove(&self.temporary);
            return Err(FolderUploadFailure::NotAllowed(FOLDER_CHANGED));
        }
        after_check();
        let content = match self.encoding {
            FolderUploadEncoding::Gzip => {
                let inflated = temporary_name()?;
                let result = self.inflate(&inflated);
                let _ = self.directory.remove(&self.temporary);
                if let Err(failure) = result {
                    let _ = self.directory.remove(&inflated);
                    return Err(failure);
                }
                inflated
            }
            _ => self.temporary.clone(),
        };
        let size = match self.directory.len_of(&content) {
            Ok(size) => size,
            Err(error) => {
                let _ = self.directory.remove(&content);
                return Err(FolderUploadFailure::Storage(error));
            }
        };
        if size != self.size {
            let _ = self.directory.remove(&content);
            return Err(FolderUploadFailure::Invalid(format!("content is {size} bytes but size says {}", self.size)));
        }
        let stored = match self.put(&content) {
            Ok(Some(stored)) => stored,
            Ok(None) => {
                let _ = self.directory.remove(&content);
                return Ok(None);
            }
            Err(failure) => {
                let _ = self.directory.remove(&content);
                return Err(failure);
            }
        };
        // 回開著的資料夾現在實際的路徑。途中被整個搬進不允許的位置(能這樣做的人本來就寫得進那裡)就收回;已經取代掉原本的就留著,不然兩份都沒了。
        match self.allowed_current_folder() {
            Some(folder) => Ok(Some((folder.join(&stored.name), stored))),
            None => {
                if stored.conflict != Some(FileConflictResult::Replaced) {
                    let _ = self.directory.remove(&stored.name);
                }
                Err(FolderUploadFailure::NotAllowed(FOLDER_CHANGED))
            }
        }
    }

    /// 把 `content` 存成要的檔名,同名照指定的處理;略過時是 `None`,`content` 還在。
    fn put(&self, content: &str) -> Result<Option<Stored>, FolderUploadFailure> {
        let stored = |name: String, renamed, conflict| Ok(Some(Stored { name, renamed, conflict }));
        match self.on_conflict {
            Some(FileConflictChoice::Skip) => match claim(&self.directory, content, &self.name).map_err(FolderUploadFailure::Storage)? {
                true => stored(self.name.clone(), false, None),
                false => Ok(None),
            },
            Some(FileConflictChoice::Replace) => {
                for _ in 0..MAXIMUM_PLACEMENTS {
                    if let Some(name) = self.to_replace()? {
                        self.directory.keep_permissions(&name, content).map_err(FolderUploadFailure::Storage)?;
                        self.directory.rename(content, &name).map_err(FolderUploadFailure::Storage)?;
                        return stored(name, false, Some(FileConflictResult::Replaced));
                    }
                    if claim(&self.directory, content, &self.name).map_err(FolderUploadFailure::Storage)? {
                        return stored(self.name.clone(), false, None);
                    }
                }
                Err(FolderUploadFailure::Storage(io::ErrorKind::AlreadyExists.into()))
            }
            choice => {
                let (name, renamed) = claim_name(&self.directory, content, &self.name)?;
                stored(name, renamed, choice.filter(|_| renamed).map(|_| FileConflictResult::KeptBoth))
            }
        }
    }

    /// 把暫存檔的 gzip 解壓到 `destination`(同資料夾的檔名);超過宣告的大小就在超過的當下中止，不多寫一個 byte。
    fn inflate(&self, destination: &str) -> Result<(), FolderUploadFailure> {
        let source = self.directory.open_read(&self.temporary).map_err(FolderUploadFailure::Storage)?;
        let mut decoder = GzDecoder::new(BufReader::new(source));
        let mut output = self.directory.create_new(destination).map_err(FolderUploadFailure::Storage)?;
        let mut buffer = [0u8; 64 * 1024];
        let mut total: u64 = 0;
        loop {
            let read = decoder
                .read(&mut buffer)
                .map_err(|error| FolderUploadFailure::Invalid(format!("gzip data is corrupt: {error}")))?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > self.size {
                return Err(FolderUploadFailure::TooLarge(format!(
                    "decompressed content is larger than the declared {} bytes",
                    self.size
                )));
            }
            output.write_all(&buffer[..read]).map_err(FolderUploadFailure::Storage)?;
        }
        output.sync_all().map_err(FolderUploadFailure::Storage)
    }
}

impl Drop for PendingFolderUpload {
    fn drop(&mut self) {
        // 先關檔:Windows 不能刪開著的檔案。
        if let Some(file) = self.file.take() {
            drop(file);
            let _ = self.directory.remove(&self.temporary);
        }
    }
}

/// `name`、`name (1)`、`name (2)`…:最後一個點之前是主檔名(開頭的點不算副檔名)。
pub(crate) fn numbered_name(name: &str, number: u32) -> String {
    if number == 0 {
        return name.to_owned();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => format!("{} ({number}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({number})"),
    }
}

/// 把 `directory` 裡的 `content` 變成 `name`(同名時改名),不覆蓋任何既有的檔案或連結。回最後的檔名與是否改名。
/// `content` 在成功時已被移走(或刪除),失敗時由呼叫端刪。
fn claim_name(directory: &Directory, content: &str, name: &str) -> Result<(String, bool), FolderUploadFailure> {
    for number in 0..MAXIMUM_RENAME_ATTEMPTS {
        let candidate = numbered_name(name, number);
        match claim(directory, content, &candidate) {
            Ok(true) => return Ok((candidate, number > 0)),
            Ok(false) => {}
            Err(error) => return Err(FolderUploadFailure::Storage(error)),
        }
    }
    Err(FolderUploadFailure::Storage(io::Error::other("too many files with the same name")))
}

/// 原子地讓 `name` 成為 `content`,絕不覆蓋既有的東西(也不跟隨 symlink)。已有同名回 `Ok(false)`。
/// 先用硬連結(同一個 syscall 就是「不存在才建立」),檔案系統不支援時改成 `create_new` 佔位再改名。
fn claim(directory: &Directory, content: &str, name: &str) -> io::Result<bool> {
    match directory.link(content, name) {
        Ok(()) => {
            let _ = directory.remove(content);
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => claim_with_placeholder(directory, content, name),
    }
}

/// 不能硬連結時:`create_new` 佔住名字(已存在就失敗，不覆蓋、不跟隨 symlink),再把暫存檔改名過去。
fn claim_with_placeholder(directory: &Directory, content: &str, name: &str) -> io::Result<bool> {
    match directory.create_new(name) {
        Ok(placeholder) => drop(placeholder),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    }
    if let Err(error) = directory.rename(content, name) {
        let _ = directory.remove(name);
        return Err(error);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_names_put_the_number_before_the_last_extension() {
        assert_eq!(numbered_name("report.pdf", 0), "report.pdf");
        assert_eq!(numbered_name("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered_name("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered_name("README", 1), "README (1)");
        assert_eq!(numbered_name(".hidden", 3), ".hidden (3)");
        assert_eq!(numbered_name("trailing.", 1), "trailing. (1)");
        assert_eq!(numbered_name("報告.md", 1), "報告 (1).md");
    }

    #[test]
    fn an_unrecognized_encoding_is_refused_before_anything_else_is_looked_at() {
        let request = FolderUploadRequest {
            folder: "/nonexistent",
            name: "a.txt",
            size: 1,
            transfer_size: 1,
            encoding: FolderUploadEncoding::Unrecognized,
            on_conflict: None,
        };

        let failure = PendingFolderUpload::begin(&request, Path::new("/nonexistent-state")).unwrap_err();

        assert!(matches!(failure, FolderUploadFailure::Invalid(message) if message.contains("encoding")));
    }

    /// 暫存資料夾的真實路徑與開著的 handle。
    fn opened_folder() -> (tempfile::TempDir, PathBuf, Directory) {
        let root = tempfile::tempdir().unwrap();
        let folder = host_files::resolve(root.path()).unwrap();
        let directory = Directory::open(&folder, &std::fs::metadata(&folder).unwrap()).unwrap();
        (root, folder, directory)
    }

    /// 兩個 bytes 的檔案,已經收到第一個。
    fn half_uploaded(folder: &Path) -> PendingFolderUpload {
        let request = FolderUploadRequest {
            folder: &folder.to_string_lossy(),
            name: "a.txt",
            size: 2,
            transfer_size: 2,
            encoding: FolderUploadEncoding::Identity,
            on_conflict: None,
        };
        let mut pending = PendingFolderUpload::begin(&request, Path::new("/nonexistent-state")).unwrap();
        pending.append(0, b"a").unwrap();
        pending
    }

    #[cfg(unix)]
    #[test]
    fn a_disk_that_fails_at_the_last_moment_leaves_nothing_behind() {
        let (_root, folder, _) = opened_folder();
        let mut pending = half_uploaded(&folder);
        // 寫得進去、但 fsync 會失敗的檔案。
        pending.file = Some(std::fs::OpenOptions::new().write(true).open("/dev/null").unwrap());

        assert!(matches!(pending.append(1, b"b"), Err(FolderUploadFailure::Storage(_))));
        drop(pending);

        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[test]
    fn a_disk_that_takes_no_more_leaves_nothing_behind() {
        let (_root, folder, _) = opened_folder();
        let mut pending = half_uploaded(&folder);
        pending.file = None;
        pending.file = Some(pending.directory.open_read(&pending.temporary).unwrap());

        assert!(matches!(pending.append(1, b"b"), Err(FolderUploadFailure::Storage(_))));
        drop(pending);

        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[test]
    fn the_placeholder_fallback_never_overwrites_and_moves_the_content() {
        let (_root, folder, directory) = opened_folder();
        let content = folder.join("temp");
        std::fs::write(&content, b"new").unwrap();
        let taken = folder.join("a.txt");
        std::fs::write(&taken, b"old").unwrap();

        assert!(!claim_with_placeholder(&directory, "temp", "a.txt").unwrap(), "同名已存在回 false");
        assert_eq!(std::fs::read(&taken).unwrap(), b"old");
        assert!(content.exists(), "沒搶到名字時暫存檔留給呼叫端處理");

        assert!(claim_with_placeholder(&directory, "temp", "b.txt").unwrap());
        assert_eq!(std::fs::read(folder.join("b.txt")).unwrap(), b"new");
        assert!(!content.exists());
    }

    #[test]
    fn claiming_a_name_with_hard_link_never_overwrites() {
        let (_root, folder, directory) = opened_folder();
        let content = folder.join("temp");
        std::fs::write(&content, b"new").unwrap();
        let taken = folder.join("a.txt");
        std::fs::write(&taken, b"old").unwrap();

        assert!(!claim(&directory, "temp", "a.txt").unwrap());
        assert_eq!(std::fs::read(&taken).unwrap(), b"old");
        assert!(claim(&directory, "temp", "b.txt").unwrap());
        assert!(!content.exists(), "取得名字後暫存檔刪掉");
    }

    #[cfg(windows)]
    #[test]
    fn the_folder_and_its_parent_cannot_be_renamed_or_removed_while_the_upload_holds_it() {
        let root = tempfile::tempdir().unwrap();
        let base = host_files::resolve(root.path()).unwrap();
        let folder = base.join("parent").join("Documents");
        std::fs::create_dir_all(&folder).unwrap();
        let state = base.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let folder_text = folder.to_string_lossy().into_owned();
        let request = FolderUploadRequest {
            folder: &folder_text,
            name: "a.txt",
            size: 5,
            transfer_size: 5,
            encoding: FolderUploadEncoding::Identity,
            on_conflict: None,
        };
        let mut upload = PendingFolderUpload::begin(&request, &state).unwrap();

        assert!(
            std::fs::rename(&folder, base.join("parent").join("moved")).is_err(),
            "持有 handle 時資料夾不能改名"
        );
        assert!(std::fs::rename(base.join("parent"), base.join("parent-moved")).is_err(), "上層也不能改名");
        // 不遞迴:`remove_dir_all` 會先刪掉資料夾裡的暫存檔(handle 只擋資料夾本身),把後面的寫入弄成 NotFound。
        // 攻擊者刪掉暫存檔只會讓上傳失敗(fail safe),不會讓檔案落到別處。
        assert!(std::fs::remove_dir(&folder).is_err(), "也不能刪");

        let outcome = upload.append(0, b"hello").unwrap();
        assert!(matches!(outcome, FolderChunkOutcome::Stored { .. }), "{outcome:?}");
        assert_eq!(std::fs::read(folder.join("a.txt")).unwrap(), b"hello");
        drop(upload);
        std::fs::rename(&folder, base.join("parent").join("moved")).expect("上傳結束後放開 handle");
    }
}

/// 攻擊者(同一台機器、能建 symlink)在檢查與寫入之間換掉資料夾:寫入只能落在當初驗證過的那個資料夾，或明確失敗。
#[cfg(all(test, unix))]
mod race_tests {
    use std::os::unix::fs::symlink;

    use super::*;

    struct Scene {
        _root: tempfile::TempDir,
        home: PathBuf,
        state: PathBuf,
    }

    impl Scene {
        fn new() -> Scene {
            let root = match std::env::var_os("PURRDR_TEST_TMPDIR") {
                Some(directory) => {
                    std::fs::create_dir_all(&directory).unwrap();
                    tempfile::tempdir_in(directory).unwrap()
                }
                None => tempfile::tempdir().unwrap(),
            };
            let home = std::fs::canonicalize(root.path()).unwrap().join("home");
            let state = home.join("host-state");
            std::fs::create_dir_all(&state).unwrap();
            Scene { _root: root, home, state }
        }

        fn folder(&self, relative: &str) -> PathBuf {
            let folder = self.home.join(relative);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        }

        fn begin(&self, folder: &Path, size: u64, observe: impl FnMut(BeginStage)) -> Result<PendingFolderUpload, FolderUploadFailure> {
            let folder = folder.to_string_lossy();
            let request = FolderUploadRequest {
                folder: &folder,
                name: "a.txt",
                size,
                transfer_size: size,
                encoding: FolderUploadEncoding::Identity,
                on_conflict: None,
            };
            PendingFolderUpload::begin_observed(&request, &self.state, observe)
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn only_temporary_files(folder: &Path) -> bool {
        names(folder).iter().all(|name| name.starts_with(".purrdr-upload."))
    }

    #[test]
    fn the_folder_swapped_for_a_symlink_after_the_last_check_still_receives_the_file() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let moved = scene.home.join("Documents-moved");
        let target = scene.folder(".ssh");
        let mut upload = scene.begin(&folder, 10, |_| {}).unwrap();
        upload.append(0, b"hello").unwrap();
        assert!(only_temporary_files(&folder), "收滿前只有暫存檔:{:?}", names(&folder));

        let outcome = upload.append_observed(5, b"world", || {
            std::fs::rename(&folder, &moved).unwrap();
            symlink(&target, &folder).unwrap();
        });

        assert!(names(&target).is_empty(), "絕不能寫進 symlink 指向的地方:{:?}", names(&target));
        let outcome = outcome.expect("寫進當初驗證過的那個資料夾");
        assert_eq!(std::fs::read(moved.join("a.txt")).unwrap(), b"helloworld");
        assert_eq!(names(&moved), vec!["a.txt".to_owned()], "暫存檔刪掉");
        assert_eq!(
            outcome,
            FolderChunkOutcome::Stored {
                received: 10,
                path: moved.join("a.txt"),
                renamed: false,
                conflict: None,
            },
            "回實際寫入的路徑"
        );
    }

    #[test]
    fn a_gzip_upload_is_inflated_into_the_verified_folder_even_after_a_swap() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let moved = scene.home.join("Documents-moved");
        let target = scene.folder(".ssh");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"hello gzip").unwrap();
        let compressed = encoder.finish().unwrap();
        let folder_text = folder.to_string_lossy().into_owned();
        let request = FolderUploadRequest {
            folder: &folder_text,
            name: "a.txt",
            size: 10,
            transfer_size: compressed.len() as u64,
            encoding: FolderUploadEncoding::Gzip,
            on_conflict: None,
        };
        let mut upload = PendingFolderUpload::begin(&request, &scene.state).unwrap();

        let outcome = upload.append_observed(0, &compressed, || {
            std::fs::rename(&folder, &moved).unwrap();
            symlink(&target, &folder).unwrap();
        });

        assert!(names(&target).is_empty(), "解壓的暫存檔也不能出現在 symlink 指向的地方:{:?}", names(&target));
        outcome.expect("寫進當初驗證過的那個資料夾");
        assert_eq!(std::fs::read(moved.join("a.txt")).unwrap(), b"hello gzip");
        assert_eq!(names(&moved), vec!["a.txt".to_owned()], "兩個暫存檔都刪掉");
    }

    #[test]
    fn a_conflicting_name_is_numbered_inside_the_verified_folder_after_a_swap() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        std::fs::write(folder.join("a.txt"), b"old").unwrap();
        let moved = scene.home.join("Documents-moved");
        let target = scene.folder("elsewhere");
        let mut upload = scene.begin(&folder, 3, |_| {}).unwrap();

        let outcome = upload.append_observed(0, b"new", || {
            std::fs::rename(&folder, &moved).unwrap();
            symlink(&target, &folder).unwrap();
        });

        assert!(names(&target).is_empty(), "{:?}", names(&target));
        assert_eq!(
            outcome.expect("改名寫進當初驗證過的那個資料夾"),
            FolderChunkOutcome::Stored {
                received: 3,
                path: moved.join("a (1).txt"),
                renamed: true,
                conflict: None,
            }
        );
        assert_eq!(std::fs::read(moved.join("a.txt")).unwrap(), b"old", "不覆蓋");
        assert_eq!(std::fs::read(moved.join("a (1).txt")).unwrap(), b"new");
        assert_eq!(names(&moved), vec!["a (1).txt".to_owned(), "a.txt".to_owned()]);
    }

    #[test]
    fn a_folder_moved_into_a_denied_place_after_the_last_check_gets_its_file_taken_back() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let inside_ssh = scene.folder(".ssh").join("Documents");
        let mut upload = scene.begin(&folder, 5, |_| {}).unwrap();

        let outcome = upload.append_observed(0, b"hello", || std::fs::rename(&folder, &inside_ssh).unwrap());

        assert!(matches!(outcome, Err(FolderUploadFailure::NotAllowed(_))), "{outcome:?}");
        assert!(names(&inside_ssh).is_empty(), "{:?}", names(&inside_ssh));
    }

    #[test]
    fn a_folder_moved_into_a_denied_place_keeps_the_file_that_was_to_be_replaced() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        std::fs::write(folder.join("a.txt"), b"old").unwrap();
        let inside_ssh = scene.folder(".ssh").join("Documents");
        let mut upload = scene.begin(&folder, 5, |_| {}).unwrap();
        upload.on_conflict = Some(FileConflictChoice::Replace);

        let outcome = upload.append_observed(0, b"hello", || std::fs::rename(&folder, &inside_ssh).unwrap());

        assert!(matches!(outcome, Err(FolderUploadFailure::NotAllowed(_))), "{outcome:?}");
        assert_eq!(names(&inside_ssh), ["a.txt"]);
        assert_eq!(std::fs::read(inside_ssh.join("a.txt")).unwrap(), b"old");
    }

    #[test]
    fn a_parent_swapped_for_a_symlink_after_the_last_check_cannot_redirect_the_file() {
        let scene = Scene::new();
        let folder = scene.folder("projects/Documents");
        let parent = scene.home.join("projects");
        let moved = scene.home.join("projects-moved");
        let decoy = scene.folder(".ssh/Documents");
        let mut upload = scene.begin(&folder, 5, |_| {}).unwrap();

        let outcome = upload.append_observed(0, b"hello", || {
            std::fs::rename(&parent, &moved).unwrap();
            symlink(scene.home.join(".ssh"), &parent).unwrap();
        });

        assert!(names(&decoy).is_empty(), "絕不能寫進 symlink 指向的地方:{:?}", names(&decoy));
        outcome.expect("寫進當初驗證過的那個資料夾");
        assert_eq!(std::fs::read(moved.join("Documents/a.txt")).unwrap(), b"hello");
        assert_eq!(names(&moved.join("Documents")), vec!["a.txt".to_owned()]);
    }

    #[test]
    fn a_folder_deleted_and_recreated_after_the_last_check_gets_nothing() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let mut upload = scene.begin(&folder, 5, |_| {}).unwrap();

        let outcome = upload.append_observed(0, b"hello", || {
            std::fs::remove_dir_all(&folder).unwrap();
            std::fs::create_dir(&folder).unwrap();
        });

        assert!(outcome.is_err(), "原本的資料夾已經不在:{outcome:?}");
        assert!(names(&folder).is_empty(), "重建的資料夾不是當初驗證的那個:{:?}", names(&folder));
    }

    #[test]
    fn the_folder_swapped_for_a_symlink_before_it_is_opened_is_refused() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let moved = scene.home.join("Documents-moved");
        let target = scene.folder(".ssh");

        let result = scene.begin(&folder, 5, |stage| {
            if stage == BeginStage::Validated {
                std::fs::rename(&folder, &moved).unwrap();
                symlink(&target, &folder).unwrap();
            }
        });

        assert!(matches!(result, Err(FolderUploadFailure::NotAllowed(_))), "{result:?}");
        assert!(names(&target).is_empty(), "{:?}", names(&target));
        assert!(names(&moved).is_empty(), "{:?}", names(&moved));
    }

    #[test]
    fn the_folder_replaced_by_another_one_before_it_is_opened_is_refused() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let original = scene.home.join("Documents-original");

        let result = scene.begin(&folder, 5, |stage| {
            if stage == BeginStage::Validated {
                std::fs::rename(&folder, &original).unwrap();
                std::fs::create_dir(&folder).unwrap();
            }
        });

        assert!(matches!(result, Err(FolderUploadFailure::NotAllowed(_))), "{result:?}");
        assert!(names(&folder).is_empty(), "{:?}", names(&folder));
        assert!(names(&original).is_empty(), "{:?}", names(&original));
    }

    #[test]
    fn the_opened_folder_moved_into_a_denied_place_is_refused_by_its_real_path() {
        let scene = Scene::new();
        let folder = scene.folder("Documents");
        let ssh = scene.folder(".ssh");
        let inside_ssh = ssh.join("Documents");

        let result = scene.begin(&folder, 5, |stage| {
            if stage == BeginStage::Opened {
                std::fs::rename(&folder, &inside_ssh).unwrap();
            }
        });

        assert!(matches!(result, Err(FolderUploadFailure::NotAllowed(_))), "{result:?}");
        assert!(names(&inside_ssh).is_empty(), "{:?}", names(&inside_ssh));
    }
}

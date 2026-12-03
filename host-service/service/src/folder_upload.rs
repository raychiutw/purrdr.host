//! 資料夾上傳(raychiutw/purrdr.host#174):把 app 給的檔案寫進使用者選的任意資料夾。
//!
//! 與 `uploads`(只寫系統暫存目錄、檔名由主機產生)不同:位置與檔名都由 app 決定，所以這裡是安全邊界。
//! 順序:大小 → 資料夾是乾淨的絕對路徑 → 檔名 → 先比對請求的路徑、解析 symlink 後再比對一次(存取規則在
//! `folder_upload_policy`)→ 在**解析後**的資料夾建隱藏暫存檔。收滿後再確認資料夾沒被換掉,gzip 解壓(超過宣告大小就中止)，
//! 以 `hard_link`(不覆蓋)取得最終檔名、同名時改名 `name (1).ext`,最後刪暫存檔;失敗或連線結束時暫存檔一律刪除。

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use crate::folder_upload_policy::{NameProblem, check_file_name, is_denied_folder};
use crate::host_files;
use crate::protocol::{FolderUploadEncoding, MAXIMUM_FILE_CHUNK, MAXIMUM_FILE_SIZE};
use crate::uploads::random_base36;

/// 同一個名稱最多試幾個編號。
const MAXIMUM_RENAME_ATTEMPTS: u32 = 10_000;

/// 資料夾上傳失敗的原因。
#[derive(Debug)]
pub(crate) enum FolderUploadFailure {
    /// 超過 `x-maximum-file-size` 或 `x-maximum-file-chunk`(傳輸或解壓後)。
    TooLarge(String),
    /// 參數不合格、offset 不連續、gzip 損壞或內容與宣告的大小不符。
    Invalid(String),
    /// 資料夾不存在或不是資料夾(不自動建立)。
    NotFound,
    /// 存取規則不允許(系統目錄、排除清單、敏感位置、敏感檔名,或資料夾在上傳途中被換掉)。
    NotAllowed(&'static str),
    Storage(io::Error),
}

impl FolderUploadFailure {
    /// 稽核紀錄的 result。
    pub fn audit_result(&self) -> &'static str {
        match self {
            FolderUploadFailure::TooLarge(_) => "too_large",
            FolderUploadFailure::Invalid(_) => "invalid",
            FolderUploadFailure::NotFound => "not_found",
            FolderUploadFailure::NotAllowed(_) => "denied",
            FolderUploadFailure::Storage(_) => "failed",
        }
    }
}

/// 一個分塊寫入後的狀態。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FolderChunkOutcome {
    Partial { received: u64 },
    Stored { received: u64, path: PathBuf, renamed: bool },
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
}

/// 進行中的上傳;drop 時還沒存成正式檔就刪掉暫存檔。
#[derive(Debug)]
pub(crate) struct PendingFolderUpload {
    /// 解析 symlink 之後的資料夾。
    folder: PathBuf,
    name: String,
    size: u64,
    transfer_size: u64,
    encoding: FolderUploadEncoding,
    state_directory: PathBuf,
    temporary: PathBuf,
    file: Option<File>,
    received: u64,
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
        NameProblem::Invalid => FolderUploadFailure::Invalid("name must be a plain file name without path separators or ..".to_owned()),
        NameProblem::Sensitive => FolderUploadFailure::NotAllowed("this file name is not allowed"),
    }
}

impl PendingFolderUpload {
    /// 開始一次上傳:檢查全部規則，通過才在目標資料夾建暫存檔;沒通過什麼都不寫。
    pub fn begin(request: &FolderUploadRequest<'_>, state_directory: &Path) -> Result<PendingFolderUpload, FolderUploadFailure> {
        if request.size > MAXIMUM_FILE_SIZE {
            return Err(FolderUploadFailure::TooLarge(format!("file is larger than {MAXIMUM_FILE_SIZE} bytes")));
        }
        if request.transfer_size > MAXIMUM_FILE_SIZE {
            return Err(FolderUploadFailure::TooLarge(format!("transfer is larger than {MAXIMUM_FILE_SIZE} bytes")));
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
        let folder = host_files::resolve(requested)
            .filter(|resolved| resolved.is_dir())
            .ok_or(FolderUploadFailure::NotFound)?;
        if is_forbidden(&folder, &state) {
            return Err(FolderUploadFailure::NotAllowed("this folder is not allowed"));
        }
        check_file_name(&folder.to_string_lossy(), request.name, windows()).map_err(name_failure)?;
        let temporary = folder.join(format!(".purrdr-upload.{}", random_base36(16).map_err(FolderUploadFailure::Storage)?));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(FolderUploadFailure::Storage)?;
        Ok(PendingFolderUpload {
            folder,
            name: request.name.to_owned(),
            size: request.size,
            transfer_size: request.transfer_size,
            encoding: request.encoding,
            state_directory: state,
            temporary,
            file: Some(file),
            received: 0,
        })
    }

    /// 宣告的內容大小(稽核用)。
    pub fn size(&self) -> u64 {
        self.size
    }

    /// 依序寫入一塊;收滿傳輸大小時檢查、解壓並存成正式檔。
    pub fn append(&mut self, offset: u64, bytes: &[u8]) -> Result<FolderChunkOutcome, FolderUploadFailure> {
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
        let file = self.file.take().expect("剛寫入的暫存檔");
        file.sync_all().map_err(FolderUploadFailure::Storage)?;
        drop(file);
        let (path, renamed) = self.store()?;
        Ok(FolderChunkOutcome::Stored {
            received: self.received,
            path,
            renamed,
        })
    }

    /// 收滿之後:確認資料夾沒被換掉、解壓、取得最終檔名。任何失敗都刪掉暫存檔(含解壓產生的)。
    fn store(&self) -> Result<(PathBuf, bool), FolderUploadFailure> {
        // 開始之後資料夾(或它的上層)可能被換成 symlink:解析後的路徑必須還是自己，而且仍通過規則。
        if host_files::resolve(&self.folder).as_deref() != Some(self.folder.as_path()) || is_forbidden(&self.folder, &self.state_directory) {
            return Err(FolderUploadFailure::NotAllowed("the folder changed during the upload"));
        }
        let content = match self.encoding {
            FolderUploadEncoding::Gzip => {
                let inflated = self
                    .folder
                    .join(format!(".purrdr-upload.{}", random_base36(16).map_err(FolderUploadFailure::Storage)?));
                let result = self.inflate(&inflated);
                let _ = std::fs::remove_file(&self.temporary);
                if let Err(failure) = result {
                    let _ = std::fs::remove_file(&inflated);
                    return Err(failure);
                }
                inflated
            }
            _ => self.temporary.clone(),
        };
        let size = std::fs::metadata(&content).map_err(FolderUploadFailure::Storage)?.len();
        if size != self.size {
            let _ = std::fs::remove_file(&content);
            return Err(FolderUploadFailure::Invalid(format!("content is {size} bytes but size says {}", self.size)));
        }
        match claim_name(&content, &self.folder, &self.name) {
            Ok(claimed) => Ok(claimed),
            Err(failure) => {
                let _ = std::fs::remove_file(&content);
                Err(failure)
            }
        }
    }

    /// 把暫存檔的 gzip 解壓到 `destination`;超過宣告的大小就在超過的當下中止，不多寫一個 byte。
    fn inflate(&self, destination: &Path) -> Result<(), FolderUploadFailure> {
        let source = File::open(&self.temporary).map_err(FolderUploadFailure::Storage)?;
        let mut decoder = GzDecoder::new(BufReader::new(source));
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(FolderUploadFailure::Storage)?;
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
            let _ = std::fs::remove_file(&self.temporary);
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

/// 把 `content` 變成 `folder` 裡的 `name`(同名時改名),不覆蓋任何既有的檔案或連結。回最後的路徑與是否改名。
/// `content` 在成功時已被移走(或刪除),失敗時由呼叫端刪。
fn claim_name(content: &Path, folder: &Path, name: &str) -> Result<(PathBuf, bool), FolderUploadFailure> {
    for number in 0..MAXIMUM_RENAME_ATTEMPTS {
        let path = folder.join(numbered_name(name, number));
        match claim(content, &path) {
            Ok(true) => return Ok((path, number > 0)),
            Ok(false) => {}
            Err(error) => return Err(FolderUploadFailure::Storage(error)),
        }
    }
    Err(FolderUploadFailure::Storage(io::Error::other("too many files with the same name")))
}

/// 原子地讓 `path` 成為 `content`,絕不覆蓋既有的東西(也不跟隨 symlink)。已有同名回 `Ok(false)`。
/// 先用 `hard_link`(同一個 syscall 就是「不存在才建立」),檔案系統不支援時改成 `create_new` 佔位再改名。
fn claim(content: &Path, path: &Path) -> io::Result<bool> {
    match std::fs::hard_link(content, path) {
        Ok(()) => {
            let _ = std::fs::remove_file(content);
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => claim_with_placeholder(content, path),
    }
}

/// 不能硬連結時:`create_new` 佔住名字(已存在就失敗，不覆蓋、不跟隨 symlink),再把暫存檔改名過去。
fn claim_with_placeholder(content: &Path, path: &Path) -> io::Result<bool> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(placeholder) => drop(placeholder),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    }
    if let Err(error) = std::fs::rename(content, path) {
        let _ = std::fs::remove_file(path);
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
        };

        let failure = PendingFolderUpload::begin(&request, Path::new("/nonexistent-state")).unwrap_err();

        assert!(matches!(failure, FolderUploadFailure::Invalid(message) if message.contains("encoding")));
    }

    #[test]
    fn the_placeholder_fallback_never_overwrites_and_moves_the_content() {
        let folder = tempfile::tempdir().unwrap();
        let content = folder.path().join("temp");
        std::fs::write(&content, b"new").unwrap();
        let taken = folder.path().join("a.txt");
        std::fs::write(&taken, b"old").unwrap();

        assert!(!claim_with_placeholder(&content, &taken).unwrap(), "同名已存在回 false");
        assert_eq!(std::fs::read(&taken).unwrap(), b"old");
        assert!(content.exists(), "沒搶到名字時暫存檔留給呼叫端處理");

        let free = folder.path().join("b.txt");
        assert!(claim_with_placeholder(&content, &free).unwrap());
        assert_eq!(std::fs::read(&free).unwrap(), b"new");
        assert!(!content.exists());
    }

    #[test]
    fn claiming_a_name_with_hard_link_never_overwrites() {
        let folder = tempfile::tempdir().unwrap();
        let content = folder.path().join("temp");
        std::fs::write(&content, b"new").unwrap();
        let taken = folder.path().join("a.txt");
        std::fs::write(&taken, b"old").unwrap();

        assert!(!claim(&content, &taken).unwrap());
        assert_eq!(std::fs::read(&taken).unwrap(), b"old");
        assert!(claim(&content, &folder.path().join("b.txt")).unwrap());
        assert!(!content.exists(), "取得名字後暫存檔刪掉");
    }
}

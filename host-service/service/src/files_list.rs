//! `files.list`(raychiutw/purrdr.host#298、ADR-0031):分頁列出允許根目錄內一個資料夾的項目。
//!
//! 路徑先過 `FileScope`(範圍外、symlink 逃逸被拒;排除與不存在對外同碼),子項目以 `FileScope::visible_child` 過濾
//! (連結本身與解析後的目標都要在範圍內、不在排除清單)。結果不分大小寫排序(同名以原樣比大小寫),cursor 是上一頁最後一個名稱
//! (十六進位編碼的不透明字串)。分頁以「串流讀取、只留下一頁份量的最小項目」完成:記憶體與逐項 stat 的工作量都只和頁大小有關,
//! 超大資料夾不會卡住或被截斷。

use std::collections::BinaryHeap;
use std::fs::Metadata;
use std::path::Path;

use crate::connection::error;
use crate::file_scope::{FileScope, ScopeError};
use crate::files_api::LIST_PAGE_SIZE;
use crate::protocol::{DirectoryEntry, ErrorCode, FilesList, FilesListResult, ServerMessage};

/// 排序鍵:不分大小寫,同名以原樣比大小寫。
type SortKey = (String, String);

fn sort_key(name: &str) -> SortKey {
    (name.to_lowercase(), name.to_owned())
}

/// 堆裡的候選項目(依排序鍵比大小,堆頂是目前最大的)。
struct Candidate {
    key: SortKey,
    entry: DirectoryEntry,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl Eq for Candidate {}
impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key.cmp(&other.key)
    }
}

pub fn list(scope: &FileScope, request: FilesList) -> ServerMessage {
    let request_id = request.request_id.clone();
    match list_page(scope, &request) {
        Ok((entries, next_cursor)) => ServerMessage::FilesListResult(FilesListResult {
            request_id,
            path: request.path,
            entries,
            next_cursor,
        }),
        Err(code) => error(Some(request_id), code, message_for(code)),
    }
}

fn message_for(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::InvalidMessage => "invalid path or cursor",
        ErrorCode::FilesOutOfScope => "path is outside the allowed roots",
        ErrorCode::FilesNotFound => "path not found",
        ErrorCode::FilesNotDirectory => "path is not a directory",
        _ => "permission denied",
    }
}

fn scope_code(error: ScopeError) -> ErrorCode {
    match error {
        ScopeError::InvalidPath => ErrorCode::InvalidMessage,
        ScopeError::OutOfScope => ErrorCode::FilesOutOfScope,
        ScopeError::NotFound => ErrorCode::FilesNotFound,
        ScopeError::PermissionDenied => ErrorCode::FilesPermissionDenied,
    }
}

fn list_page(scope: &FileScope, request: &FilesList) -> Result<(Vec<DirectoryEntry>, Option<String>), ErrorCode> {
    let after = match request.cursor.as_deref() {
        Some(cursor) => Some(decode_cursor(cursor).ok_or(ErrorCode::InvalidMessage)?),
        None => None,
    };
    let page_size = request.limit.map_or(LIST_PAGE_SIZE, |limit| (limit.max(1) as u64).min(LIST_PAGE_SIZE)) as usize;

    let scoped = scope.resolve_existing(&request.path).map_err(scope_code)?;
    if !std::fs::metadata(&scoped.resolved).map_err(|_| ErrorCode::FilesNotFound)?.is_dir() {
        return Err(ErrorCode::FilesNotDirectory);
    }
    let reader = std::fs::read_dir(&scoped.resolved).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => ErrorCode::FilesPermissionDenied,
        _ => ErrorCode::FilesNotFound,
    })?;

    // 多留一筆:有第 page_size + 1 筆就代表還有下一頁。
    let wanted = page_size + 1;
    let mut heap: BinaryHeap<Candidate> = BinaryHeap::with_capacity(wanted + 1);
    for item in reader.flatten() {
        let Some(name) = item.file_name().into_string().ok() else { continue };
        let key = sort_key(&name);
        if after.as_ref().is_some_and(|after| key <= *after) {
            continue;
        }
        // 已經排不進這一頁的,不必再 stat。
        if heap.len() >= wanted && heap.peek().is_some_and(|largest| key >= largest.key) {
            continue;
        }
        if let Some(entry) = entry_for(scope, &scoped.resolved, &name) {
            heap.push(Candidate { key, entry });
            if heap.len() > wanted {
                heap.pop();
            }
        }
    }
    let mut sorted = heap.into_sorted_vec();
    let has_more = sorted.len() > page_size;
    sorted.truncate(page_size);
    let next_cursor = has_more.then(|| sorted.last().map(|last| encode_cursor(&last.entry.name))).flatten();
    Ok((sorted.into_iter().map(|candidate| candidate.entry).collect(), next_cursor))
}

/// 一個可見的子項目(以解析後的目標判斷類型、大小、修改時間);目標不存在、在範圍外或排除清單、不是資料夾或一般檔案就不列。
fn entry_for(scope: &FileScope, parent: &Path, name: &str) -> Option<DirectoryEntry> {
    let target = scope.visible_child(parent, name)?;
    let metadata = std::fs::metadata(&target).ok()?;
    let is_directory = metadata.is_dir();
    if !is_directory && !metadata.is_file() {
        return None;
    }
    let is_symlink = std::fs::symlink_metadata(parent.join(name)).ok()?.file_type().is_symlink();
    Some(DirectoryEntry {
        name: name.to_owned(),
        is_directory,
        size: (!is_directory).then(|| i64::try_from(metadata.len()).unwrap_or(i64::MAX)),
        modified_at: modified_millis(&metadata),
        is_symlink: is_symlink.then_some(true),
    })
}

fn modified_millis(metadata: &Metadata) -> Option<i64> {
    let since_epoch = metadata.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_millis()).ok()
}

fn encode_cursor(name: &str) -> String {
    name.bytes().map(|byte| format!("{byte:02x}")).collect()
}

/// 解碼 cursor 成排序鍵;不是自己發出的格式回 `None`(外層包成 `Err`)。
fn decode_cursor(cursor: &str) -> Option<SortKey> {
    if cursor.is_empty() || !cursor.len().is_multiple_of(2) || !cursor.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..cursor.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&cursor[index..index + 2], 16).ok())
        .collect();
    let name = String::from_utf8(bytes?).ok()?;
    Some(sort_key(&name))
}

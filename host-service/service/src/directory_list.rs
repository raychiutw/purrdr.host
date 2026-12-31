//! 資料夾瀏覽(raychiutw/purrdr.host#26、#171):`directory.list` 回一個資料夾裡的子資料夾名稱;
//! 要求 `include_files` 時另回檔案與資料夾項目(名稱、大小、修改時間),絕不回檔案內容。
//! 排除清單與主機取檔共用(`host_files::is_excluded`);symlink 先解析再比對，排除的子項目直接不列。

use std::path::{Path, PathBuf};

use crate::file_replacement;
use crate::host_files;

/// 一次最多回傳的子資料夾數;多的以 `truncated` 告知。
pub const MAXIMUM_ENTRIES: usize = 1000;

/// 資料夾裡的一個項目(`include_files` 時才收集)。
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_directory: bool,
    /// 檔案大小;資料夾沒有。
    pub size: Option<u64>,
    /// 修改時間(epoch 毫秒);讀不到(或早於 epoch)時沒有。
    pub modified_at: Option<u64>,
    /// 這個項目是 symlink(其餘欄位仍以解析後的目標為準)。
    pub is_symlink: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Listing {
    pub directories: Vec<String>,
    /// 只有要求含檔案(`include_files`)時才有:資料夾與檔案混合。
    pub entries: Option<Vec<Entry>>,
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ListError {
    /// 不是乾淨的絕對路徑(相對路徑、`.`／`..` 段落、控制字元)。
    InvalidPath,
    NotFound,
    /// 資料夾本身在排除清單或是主機服務資料夾。
    NotAllowed,
    Unreadable,
}

/// 最多讀幾個目錄項目就停(資料夾可能有幾十萬個項目):限制的是工作量，不只是回覆大小。
const MAXIMUM_SCANNED_ENTRIES: usize = 10_000;

/// 列出 `path` 的子資料夾;`include_files` 時另外列出檔案(含大小與修改時間)。
/// `state_directory` 是主機服務資料夾(一律不列、不進入)。
pub fn list(path: &str, state_directory: &Path, include_files: bool) -> Result<Listing, ListError> {
    list_with_scan_limit(path, state_directory, include_files, MAXIMUM_SCANNED_ENTRIES)
}

fn list_with_scan_limit(path: &str, state_directory: &Path, include_files: bool, scan_limit: usize) -> Result<Listing, ListError> {
    if !host_files::is_plain_absolute(path) {
        return Err(ListError::InvalidPath);
    }
    let requested = Path::new(path);
    let state = host_files::resolve(state_directory).unwrap_or_else(|| state_directory.to_owned());
    let forbidden = |candidate: &Path| host_files::is_excluded(candidate) || host_files::is_under_or_same(candidate, &state);

    if forbidden(requested) {
        return Err(ListError::NotAllowed);
    }
    let resolved = host_files::resolve(requested).filter(|resolved| resolved.is_dir()).ok_or(ListError::NotFound)?;
    if forbidden(&resolved) {
        return Err(ListError::NotAllowed);
    }
    let mut entries = std::fs::read_dir(&resolved).map_err(|_| ListError::Unreadable)?;

    let staged = file_replacement::staged_in(&state, &resolved);
    let scanned: Vec<_> = entries.by_ref().take(scan_limit).collect();
    // 還有沒讀的項目:結果不完整。
    let scan_truncated = entries.next().is_some();
    let mut items: Vec<Entry> = scanned
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if staged.contains(&name) {
                return None;
            }
            let child: PathBuf = resolved.join(&name);
            // symlink 以解析後的目標判斷(目標不存在就略過),目標與連結本身都要通過排除清單。
            let is_symlink = entry.file_type().ok()?.is_symlink();
            let target = if is_symlink { host_files::resolve(&child)? } else { child.clone() };
            if forbidden(&child) || forbidden(&target) {
                return None;
            }
            let metadata = std::fs::metadata(&target).ok()?;
            if metadata.is_dir() {
                return Some(Entry {
                    name,
                    is_directory: true,
                    size: None,
                    modified_at: modified_millis(&metadata),
                    is_symlink,
                });
            }
            // 只列一般檔案(不列 socket、FIFO、裝置)。
            (include_files && metadata.is_file()).then(|| Entry {
                name,
                is_directory: false,
                size: Some(metadata.len()),
                modified_at: modified_millis(&metadata),
                is_symlink,
            })
        })
        .collect();
    items.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    let directories: Vec<String> = items.iter().filter(|item| item.is_directory).map(|item| item.name.clone()).collect();
    let counted = if include_files { items.len() } else { directories.len() };
    let truncated = scan_truncated || counted > MAXIMUM_ENTRIES;
    items.truncate(MAXIMUM_ENTRIES);
    Ok(Listing {
        directories: directories.into_iter().take(MAXIMUM_ENTRIES).collect(),
        entries: include_files.then_some(items),
        truncated,
    })
}

fn modified_millis(metadata: &std::fs::Metadata) -> Option<u64> {
    let elapsed = metadata.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(elapsed.as_millis()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanning_stops_at_the_scan_limit_and_reports_truncated() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..20 {
            std::fs::create_dir(root.path().join(format!("d{index:02}"))).unwrap();
        }
        let state = tempfile::tempdir().unwrap();

        let listing = list_with_scan_limit(root.path().to_str().unwrap(), state.path(), false, 5).unwrap();

        assert!(listing.truncated);
        assert_eq!(listing.directories.len(), 5, "只掃前 5 個項目");
        let all = list_with_scan_limit(root.path().to_str().unwrap(), state.path(), false, 20).unwrap();
        assert!(!all.truncated);
        assert_eq!(all.directories.len(), 20);
    }
}

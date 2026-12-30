//! 瀏覽主機上的資料夾。路徑的寫法隨主機的系統,不是這台電腦的。

use purrdr_protocol::{ClientMessage, DirectoryList, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::Host;

/// 主機上一個資料夾裡的子資料夾,依名稱排序;隱藏的也在,主機不讓裝置看的不在。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FolderListing {
    /// 完整路徑,可以交給 [`Connection::create_workspace`](crate::Connection::create_workspace)。
    pub path: String,
    /// 上一層的完整路徑;已經在最上層時是空的。
    pub parent: Option<String>,
    pub folders: Vec<Folder>,
    /// 資料夾太多,主機只給了前面一段。
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Folder {
    /// 一行,已去掉控制字元。
    pub name: String,
    /// 完整路徑。
    pub path: String,
}

pub(crate) async fn list(host: &Host, folder: Option<&str>) -> Result<FolderListing, Error> {
    host.require(Capability::Folders)?;
    let folder = match folder {
        Some(folder) => folder.to_owned(),
        None => host.greeting.home().ok_or(Error::FolderUnreadable)?,
    };
    let list = |request_id| {
        ClientMessage::DirectoryList(DirectoryList {
            request_id,
            path: folder,
            include_files: None,
        })
    };
    let ServerMessage::DirectoryListResult(listed) = host.read(Capability::Folders, Error::InvalidFolder, list).await? else {
        return Err(Error::ConnectionFailed);
    };
    let folders = listed.directories.iter();
    Ok(FolderListing {
        folders: folders
            .map(|name| Folder {
                name: printable(name),
                path: child(&listed.path, name),
            })
            .collect(),
        parent: parent(&listed.path),
        truncated: listed.truncated,
        path: listed.path,
    })
}

pub(crate) fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || separators(path).len() > 1
}

/// 路徑的分隔符號;Windows 的路徑以磁碟機代號或 `\\` 開頭,`/` 也能分隔。
fn separators(path: &str) -> &'static [char] {
    let mut characters = path.chars();
    let has_drive = characters.next().is_some_and(|first| first.is_ascii_alphabetic()) && characters.next() == Some(':');
    if has_drive || path.starts_with(r"\\") { &['\\', '/'] } else { &['/'] }
}

pub(crate) fn child(folder: &str, name: &str) -> String {
    let separators = separators(folder);
    format!("{}{}{name}", folder.trim_end_matches(separators), separators[0])
}

/// 路徑最後的名稱;最上層沒有。
pub(crate) fn name_of(path: &str) -> Option<&str> {
    let separators = separators(path);
    let name = path.trim_end_matches(separators).rsplit(separators).next()?;
    let is_drive = separators.len() > 1 && name.ends_with(':');
    (!name.is_empty() && !is_drive).then_some(name)
}

fn parent(folder: &str) -> Option<String> {
    let separators = separators(folder);
    let folder = folder.trim_end_matches(separators);
    let (above, _) = folder.rsplit_once(separators)?;
    let above = above.trim_end_matches(separators);
    if folder.starts_with(r"\\") {
        let depth = above.split(separators).filter(|part| !part.is_empty()).count();
        return (depth >= 2).then(|| above.to_owned());
    }
    let is_top = above.is_empty() || above.ends_with(':') && separators.len() > 1;
    Some(if is_top { format!("{above}{}", separators[0]) } else { above.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_a_path_follows_the_system_of_the_host() {
        for (path, name) in [
            ("/a/b/", Some("b")),
            (r"/a/b\c", Some(r"b\c")),
            ("/", None),
            (r"C:\a\b.txt", Some("b.txt")),
            ("C:/a/b", Some("b")),
            (r"C:\", None),
            (r"\\nas\share\b", Some("b")),
        ] {
            assert_eq!(name_of(path), name, "{path}");
        }
    }

    #[test]
    fn paths_follow_the_system_of_the_host() {
        for (folder, inside, above) in [
            ("/", "/a", None),
            ("/a", "/a/a", Some("/")),
            ("/a/b/", "/a/b/a", Some("/a")),
            (r"/a\b", r"/a\b/a", Some("/")),
            (r"C:\", r"C:\a", None),
            (r"C:\b", r"C:\b\a", Some(r"C:\")),
            (r"C:\b\c", r"C:\b\c\a", Some(r"C:\b")),
            ("C:/b/c", r"C:/b/c\a", Some("C:/b")),
            (r"\\nas\share", r"\\nas\share\a", None),
            (r"\\nas\share\b", r"\\nas\share\b\a", Some(r"\\nas\share")),
        ] {
            assert_eq!((child(folder, "a").as_str(), parent(folder).as_deref()), (inside, above), "{folder}");
        }
    }
}

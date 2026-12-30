//! 資料夾上傳的目標資料夾 handle(raychiutw/purrdr.host#174):開始上傳時開啟一次，之後的寫入都落在這個 handle 指的資料夾，
//! 檢查之後資料夾(或上層)才被換成 symlink 也改不了寫入的位置。
//!
//! - Unix:從 `/` 逐層以 `O_DIRECTORY | O_NOFOLLOW` 開啟已解析的真實路徑(任何一層是 symlink 就失敗)，開啟後以 `fstat` 的
//!   dev/ino 對照驗證時的結果;之後暫存檔、解壓、`linkat`、`renameat`、刪除全部以這個 dirfd 相對操作，不再用路徑字串。
//!   用 `rustix`(已在相依樹內，經 gix-index),不需要 unsafe。
//! - Windows:以 `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` 開資料夾 handle,share mode 不含
//!   `FILE_SHARE_DELETE`,上傳期間一直持有：資料夾在期間不能被改名、刪除或替換(NTFS 也不允許改名有開著 handle 的資料夾
//!   的上層)。寫檔仍用路徑，但路徑指的就是持有 handle 的那個資料夾。

use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use crate::host_files;

/// 開著的目標資料夾。
#[derive(Debug)]
pub(crate) struct Directory {
    handle: File,
    #[cfg(windows)]
    path: PathBuf,
}

impl Directory {
    /// 開啟 `path`(已解析 symlink 的真實路徑);`expected` 是驗證時取得的資料夾資訊，開到的必須是同一個(Unix 比 dev/ino)。
    pub fn open(path: &Path, expected: &Metadata) -> io::Result<Directory> {
        open_directory(path, expected)
    }

    /// handle 現在實際所在的路徑(macOS `F_GETPATH`、Linux `/proc/self/fd`、Windows `GetFinalPathNameByHandle`)。
    pub fn current_path(&self) -> Option<PathBuf> {
        use filepath::FilePath;
        self.handle.path().ok().and_then(|path| host_files::without_verbatim_prefix(&path))
    }
}

/// 兩個路徑是否同一個(Windows 不分大小寫)。
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    host_files::is_under_or_same(left, right) && host_files::is_under_or_same(right, left)
}

#[cfg(unix)]
mod platform {
    use std::fs::{File, Metadata};
    use std::io::{self, ErrorKind};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path};

    use rustix::fs::{AtFlags, FileType, Mode, OFlags};

    use super::Directory;

    /// 只用來當 dirfd 的開啟方式:Linux 用 `O_PATH`(只有執行權限的上層也開得了),其他平台唯讀。
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const DIRECTORY_ACCESS: OFlags = OFlags::PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const DIRECTORY_ACCESS: OFlags = OFlags::RDONLY;

    /// 開資料夾時每一層都用的旗標:任何一層是 symlink 都失敗(`ELOOP`／`ENOTDIR`)。
    fn directory_flags() -> OFlags {
        DIRECTORY_ACCESS | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    pub(super) fn open_directory(path: &Path, expected: &Metadata) -> io::Result<Directory> {
        let flags = directory_flags();
        let mut handle = File::from(rustix::fs::open("/", flags, Mode::empty())?);
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => handle = File::from(rustix::fs::openat(&handle, name, flags, Mode::empty())?),
                _ => return Err(io::Error::new(ErrorKind::InvalidInput, "folder must be a plain absolute path")),
            }
        }
        let opened = rustix::fs::fstat(&handle)?;
        if opened.st_dev as u64 != expected.dev() || opened.st_ino as u64 != expected.ino() {
            return Err(io::Error::other("the folder changed before it could be opened"));
        }
        Ok(Directory { handle })
    }

    impl Directory {
        /// 在資料夾裡建新檔(已存在就失敗，不跟隨 symlink)。
        pub fn create_new(&self, name: &str) -> io::Result<File> {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            Ok(File::from(rustix::fs::openat(&self.handle, name, flags, Mode::from_raw_mode(0o666))?))
        }

        /// 開資料夾裡的檔案來讀(不跟隨 symlink)。
        pub fn open_read(&self, name: &str) -> io::Result<File> {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            Ok(File::from(rustix::fs::openat(&self.handle, name, flags, Mode::empty())?))
        }

        /// 資料夾裡檔案的大小(不跟隨 symlink)。
        pub fn len_of(&self, name: &str) -> io::Result<u64> {
            Ok(rustix::fs::statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW)?.st_size as u64)
        }

        /// `name` 是不是資料夾(symlink 本身不是);沒有這個項目是 `None`。
        pub fn is_directory(&self, name: &str) -> io::Result<Option<bool>> {
            match rustix::fs::statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode).is_dir())),
                Err(rustix::io::Errno::NOENT) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        /// 讓 `new` 的權限和要被它取代的 `old` 一樣;`old` 是 symlink 時不改。
        pub fn keep_permissions(&self, old: &str, new: &str) -> io::Result<()> {
            let stat = |name| rustix::fs::statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW);
            let (old, now) = (stat(old)?, stat(new)?);
            let permissions = |mode| Mode::from_raw_mode(mode) & (Mode::RWXU | Mode::RWXG | Mode::RWXO);
            let wanted = permissions(old.st_mode);
            if FileType::from_raw_mode(old.st_mode).is_file() && wanted != permissions(now.st_mode) {
                rustix::fs::chmodat(&self.handle, new, wanted, AtFlags::empty())?;
            }
            Ok(())
        }

        /// 硬連結 `from` 成 `to`;`to` 已存在(含 symlink)回 `AlreadyExists`,不覆蓋、不跟隨。
        pub fn link(&self, from: &str, to: &str) -> io::Result<()> {
            Ok(rustix::fs::linkat(&self.handle, from, &self.handle, to, AtFlags::empty())?)
        }

        /// 同資料夾內改名(會取代 `to`)。
        pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            Ok(rustix::fs::renameat(&self.handle, from, &self.handle, to)?)
        }

        /// 刪掉資料夾裡的檔案(symlink 本身，不跟隨)。
        pub fn remove(&self, name: &str) -> io::Result<()> {
            Ok(rustix::fs::unlinkat(&self.handle, name, AtFlags::empty())?)
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE};

    use super::Directory;

    pub(super) fn open_directory(path: &Path, _expected: &Metadata) -> io::Result<Directory> {
        // 不給 FILE_SHARE_DELETE:持有期間別人不能以刪除權限開它，也就不能改名、刪除或替換。
        // FILE_FLAG_OPEN_REPARSE_POINT:最後一層若被換成 junction／symlink,開到的是連結本身，下面就會被擋。
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = handle.metadata()?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(io::Error::other("the folder changed before it could be opened"));
        }
        Ok(Directory { handle, path: path.to_owned() })
    }

    impl Directory {
        pub fn create_new(&self, name: &str) -> io::Result<File> {
            OpenOptions::new().write(true).create_new(true).open(self.path.join(name))
        }

        pub fn open_read(&self, name: &str) -> io::Result<File> {
            File::open(self.path.join(name))
        }

        pub fn len_of(&self, name: &str) -> io::Result<u64> {
            Ok(std::fs::symlink_metadata(self.path.join(name))?.len())
        }

        pub fn is_directory(&self, name: &str) -> io::Result<Option<bool>> {
            match std::fs::symlink_metadata(self.path.join(name)) {
                Ok(metadata) => Ok(Some(metadata.is_dir())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }

        pub fn keep_permissions(&self, _old: &str, _new: &str) -> io::Result<()> {
            Ok(())
        }

        pub fn link(&self, from: &str, to: &str) -> io::Result<()> {
            std::fs::hard_link(self.path.join(from), self.path.join(to))
        }

        pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            std::fs::rename(self.path.join(from), self.path.join(to))
        }

        pub fn remove(&self, name: &str) -> io::Result<()> {
            std::fs::remove_file(self.path.join(name))
        }
    }
}

use platform::open_directory;

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let root = match std::env::var_os("PURRDR_TEST_TMPDIR") {
            Some(directory) => {
                std::fs::create_dir_all(&directory).unwrap();
                tempfile::tempdir_in(directory).unwrap()
            }
            None => tempfile::tempdir().unwrap(),
        };
        let base = std::fs::canonicalize(root.path()).unwrap();
        (root, base)
    }

    #[test]
    fn a_symlink_as_the_folder_itself_is_not_followed() {
        let (_root, base) = scratch();
        let target = base.join("target");
        std::fs::create_dir(&target).unwrap();
        let link = base.join("link");
        symlink(&target, &link).unwrap();

        let opened = Directory::open(&link, &std::fs::metadata(&target).unwrap());

        assert!(opened.is_err(), "最後一層是 symlink 也不能跟隨:{opened:?}");
    }

    #[test]
    fn a_symlink_in_a_parent_is_not_followed() {
        let (_root, base) = scratch();
        let target = base.join("real/inner");
        std::fs::create_dir_all(&target).unwrap();
        symlink(base.join("real"), base.join("link")).unwrap();

        let opened = Directory::open(&base.join("link/inner"), &std::fs::metadata(&target).unwrap());

        assert!(opened.is_err(), "上層是 symlink 也不能跟隨:{opened:?}");
    }

    #[test]
    fn a_different_folder_at_the_same_path_is_refused() {
        let (_root, base) = scratch();
        let folder = base.join("folder");
        std::fs::create_dir(&folder).unwrap();
        let validated = std::fs::metadata(&folder).unwrap();
        std::fs::rename(&folder, base.join("old")).unwrap();
        std::fs::create_dir(&folder).unwrap();

        assert!(Directory::open(&folder, &validated).is_err(), "dev/ino 不同就不是驗證過的那個");
        assert!(Directory::open(&folder, &std::fs::metadata(&folder).unwrap()).is_ok());
    }

    #[test]
    fn operations_follow_the_opened_folder_after_it_is_renamed() {
        let (_root, base) = scratch();
        let folder = base.join("folder");
        std::fs::create_dir(&folder).unwrap();
        let directory = Directory::open(&folder, &std::fs::metadata(&folder).unwrap()).unwrap();
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::rename(&folder, base.join("moved")).unwrap();
        symlink(&elsewhere, &folder).unwrap();

        drop(directory.create_new("a").unwrap());
        directory.link("a", "b").unwrap();
        directory.rename("b", "c").unwrap();
        directory.remove("a").unwrap();

        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert!(base.join("moved/c").exists());
        assert!(same_path(&directory.current_path().unwrap(), &base.join("moved")));
    }
}

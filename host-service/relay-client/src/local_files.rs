//! 這台電腦上的檔案:傳輸時讀來源、寫目的。寫入先放暫存檔,完整了才換成正式的名稱;傳輸從不覆蓋。

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use tokio::task::spawn_blocking;

use crate::error::Error;

/// 同名時最多試幾個名稱。
pub(crate) const NAMES: u32 = 1000;

/// 檔案系統的工作不佔住非同步的執行緒。
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    spawn_blocking(work).await.unwrap_or(Err(Error::LocalFile))
}

pub(crate) fn failed(_: io::Error) -> Error {
    Error::LocalFile
}

/// 寫到一半的檔案;沒有 [`Partial::keep`] 或 [`Partial::replace`] 就刪掉。
pub(crate) struct Partial {
    file: Option<File>,
    folder: PathBuf,
    path: PathBuf,
}

impl Partial {
    pub(crate) fn create(folder: &Path) -> Result<Self, Error> {
        Partial::open(folder, &mut OpenOptions::new())
    }

    /// 只有自己能讀寫。
    pub(crate) fn create_private(folder: &Path) -> Result<Self, Error> {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        Partial::open(folder, &mut options)
    }

    fn open(folder: &Path, options: &mut OpenOptions) -> Result<Self, Error> {
        let mut unique = [0; 8];
        getrandom::fill(&mut unique).map_err(|_| Error::LocalFile)?;
        let path = folder.join(format!(".purrdr-{:016x}.part", u64::from_be_bytes(unique)));
        let file = options.write(true).create_new(true).open(&path).map_err(failed)?;
        Ok(Partial {
            file: Some(file),
            folder: folder.to_owned(),
            path,
        })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.file.as_mut().ok_or(Error::LocalFile)?.write_all(bytes).map_err(failed)
    }

    /// 取代 `path`,中斷時 `path` 還是原來的內容。
    pub(crate) fn replace(mut self, path: &Path) -> Result<(), Error> {
        let file = self.file.take().ok_or(Error::LocalFile)?;
        file.sync_all().map_err(failed)?;
        drop(file);
        fs::rename(&self.path, path).map_err(failed)
    }

    /// 換成 `name`;同名的已經在時加上編號。回最後的路徑與有沒有改名。
    pub(crate) fn keep(mut self, name: &str) -> Result<(PathBuf, bool), Error> {
        let file = self.file.take().ok_or(Error::LocalFile)?;
        file.sync_all().map_err(failed)?;
        drop(file);
        for number in 0..NAMES {
            let path = self.folder.join(numbered(name, number));
            match self.claim(&path) {
                Ok(()) => return Ok((path, number > 0)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(failed(error)),
            }
        }
        Err(Error::LocalFile)
    }

    /// 硬連結在已經有東西時會失敗,不會覆蓋;不支援的檔案系統先佔住名稱再換過去。
    fn claim(&self, path: &Path) -> io::Result<()> {
        match fs::hard_link(&self.path, path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                drop(OpenOptions::new().write(true).create_new(true).open(path)?);
                fs::rename(&self.path, path).inspect_err(|_| {
                    let _ = fs::remove_file(path);
                })
            }
            linked => linked,
        }
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

/// 在 `folder` 裡建一個新的資料夾;同名的已經在時加上編號。
pub(crate) fn create_folder(folder: &Path, name: &str) -> Result<(PathBuf, bool), Error> {
    for number in 0..NAMES {
        let path = folder.join(numbered(name, number));
        match fs::create_dir(&path) {
            Ok(()) => return Ok((path, number > 0)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(failed(error)),
        }
    }
    Err(Error::LocalFile)
}

/// 接著讀 `length` bytes;檔案變短了是 [`Error::FileChanged`]。
pub(crate) fn read(file: &mut File, length: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = vec![0; length];
    match file.read_exact(&mut bytes) {
        Ok(()) => Ok(bytes),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Err(Error::FileChanged),
        Err(error) => Err(failed(error)),
    }
}

/// `name`、`name (1)`、`name (2)`……編號在副檔名前面;和主機同一個規則。
pub(crate) fn numbered(name: &str, number: u32) -> String {
    if number == 0 {
        return name.to_owned();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => format!("{} ({number}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({number})"),
    }
}

/// 只是一個名稱,接在資料夾後面不會跑到別的地方;也是這台電腦的系統收的檔名。
pub(crate) fn is_name(name: &str) -> bool {
    is_name_on(name, cfg!(windows))
}

fn is_name_on(name: &str, windows: bool) -> bool {
    is_plain_name(name) && (!windows || is_windows_name(name))
}

/// 不含路徑也沒有控制字元;各系統自己的規則另外看。
pub(crate) fn is_plain_name(name: &str) -> bool {
    let is_path = matches!(name, "" | "." | "..") || name.contains(['/', '\\']);
    !is_path && !name.chars().any(char::is_control)
}

fn is_windows_name(name: &str) -> bool {
    if name.contains([':', '<', '>', '|', '?', '*', '"']) || name.ends_with(['.', ' ']) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_lowercase();
    let is_port = |prefix: &str| stem.strip_prefix(prefix).is_some_and(|digit| matches!(digit.as_bytes(), [b'1'..=b'9']));
    !(matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") || is_port("com") || is_port("lpt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_leads_somewhere_else_is_not_a_name() {
        for name in ["", ".", "..", "../x", "a/b", r"a\b", "/etc/passwd", "a\nb"] {
            assert!(!is_name_on(name, false) && !is_name_on(name, true), "{name:?}");
        }
        for name in ["C:x", "x:stream", "nul", "CON.txt", "com1", "x.", "x "] {
            assert!(is_name_on(name, false) && !is_name_on(name, true), "{name:?}");
        }
        for name in ["報告.md", ".hidden", "a..b", "com10", "console.log"] {
            assert!(is_name_on(name, false) && is_name_on(name, true), "{name:?}");
        }
    }

    #[test]
    fn the_number_goes_before_the_extension() {
        let numbered = |name| numbered(name, 2);
        assert_eq!(
            ["a.tar.gz", "README", ".env", "x."].map(numbered),
            ["a.tar (2).gz", "README (2)", ".env (2)", "x. (2)"]
        );
    }
}

//! 寫檔：讀的一方不會讀到寫一半的檔。

use std::fs;
use std::path::Path;

/// 以暫存檔寫好再換上(讀的一方不會讀到寫一半的檔);已存在的檔案沿用原本的權限,symlink 寫到它指向的檔案。
pub(crate) fn write_atomically(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_atomically_with_mode(path, contents, None)
}

/// 同 `write_atomically`;給了 `mode`(Unix)就在換上之前設在暫存檔上，檔案一出現就是這個權限。
pub(crate) fn write_atomically_with_mode(path: &Path, contents: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    write_atomically_prepared(path, contents, mode, &|_| Ok(()))
}

/// 同 `write_atomically_with_mode`;`prepare` 在換上之前對暫存檔做最後處理(例如設定 Windows 的存取控制)，失敗就不換上。
pub(crate) fn write_atomically_prepared(
    path: &Path,
    contents: &[u8],
    mode: Option<u32>,
    prepare: &dyn Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if let Some(directory) = target.parent() {
        fs::create_dir_all(directory)?;
    }
    let name = target.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    // 每次寫入各用自己的暫存檔名(行程 id 加隨機字尾):同時有兩個寫入也不會互相覆蓋或誤刪對方的暫存檔。
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|error| std::io::Error::other(error.to_string()))?;
    let suffix: String = suffix.iter().map(|byte| format!("{byte:02x}")).collect();
    let temporary = target.with_file_name(format!(".{name}.{}.{suffix}.purrdr-tmp", std::process::id()));
    let written = (|| {
        fs::write(&temporary, contents)?;
        if let Ok(existing) = fs::metadata(&target) {
            fs::set_permissions(&temporary, existing.permissions())?;
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        prepare(&temporary)?;
        fs::rename(&temporary, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

//! 寫檔：讀的一方不會讀到寫一半的檔。

use std::fs;
use std::path::Path;

/// 建立缺的上層資料夾;呼叫端要求私有檔案(給了 `mode`)時,新建的資料夾在 Unix 上是 0700,不能比檔案更開放。已存在的資料夾不動。
fn create_parent_directories(directory: &Path, mode: Option<u32>) -> std::io::Result<()> {
    #[cfg(unix)]
    if mode.is_some() {
        use std::os::unix::fs::DirBuilderExt;
        return fs::DirBuilder::new().recursive(true).mode(0o700).create(directory);
    }
    #[cfg(not(unix))]
    let _ = mode;
    fs::create_dir_all(directory)
}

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
        create_parent_directories(directory, mode)?;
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

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_private_file_gets_private_parent_directories_that_did_not_exist() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("a").join("b").join("secret.json");

        write_atomically_with_mode(&target, b"x", Some(0o600)).unwrap();

        assert_eq!(mode_of(&target), 0o600);
        assert_eq!(mode_of(&root.path().join("a")), 0o700);
        assert_eq!(mode_of(&root.path().join("a").join("b")), 0o700);
    }

    #[test]
    fn existing_parent_directories_keep_their_mode() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("shared");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();

        write_atomically_with_mode(&directory.join("secret.json"), b"x", Some(0o600)).unwrap();

        assert_eq!(mode_of(&directory), 0o755);
    }
}

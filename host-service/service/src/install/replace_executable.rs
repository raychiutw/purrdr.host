//! 安裝時覆寫執行檔:Windows 不能寫入執行中的 exe,但可以改名,所以失敗時先改名再複製。

use std::io;
use std::path::{Path, PathBuf};

fn leftover_path(destination: &Path) -> PathBuf {
    let mut name = destination.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    destination.with_file_name(name)
}

/// 把 `source` 複製到 `destination`;`copy` 失敗而目的檔存在時,把它改名成 `<name>.old` 再複製,
/// 成功後盡力刪掉 `.old`(刪不掉留著,下次安裝清)。第二次複製也失敗就把原檔改名換回來。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn copy_replacing(source: &Path, destination: &Path, copy: &dyn Fn(&Path, &Path) -> io::Result<u64>) -> io::Result<()> {
    let leftover = leftover_path(destination);
    let _ = std::fs::remove_file(&leftover);
    let first_failure = match copy(source, destination) {
        Ok(_) => return Ok(()),
        Err(failure) if destination.exists() => failure,
        Err(failure) => return Err(failure),
    };
    std::fs::rename(destination, &leftover).map_err(|_| first_failure)?;
    if let Err(failure) = copy(source, destination) {
        let _ = std::fs::remove_file(destination);
        let _ = std::fs::rename(&leftover, destination);
        return Err(failure);
    }
    let _ = std::fs::remove_file(&leftover);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refuse_when_destination_exists(source: &Path, destination: &Path) -> io::Result<u64> {
        if destination.exists() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "in use"));
        }
        std::fs::copy(source, destination)
    }

    #[test]
    fn a_destination_that_cannot_be_overwritten_is_renamed_aside_and_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let (source, destination) = (folder.path().join("new"), folder.path().join("service.exe"));
        std::fs::write(&source, "v2").unwrap();
        std::fs::write(&destination, "v1").unwrap();
        std::fs::write(folder.path().join("service.exe.old"), "older").unwrap();

        copy_replacing(&source, &destination, &refuse_when_destination_exists).unwrap();

        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "v2");
        assert!(!folder.path().join("service.exe.old").exists(), "刪得掉就刪");
    }

    #[test]
    fn a_normal_copy_leaves_no_old_file_and_clears_a_stale_one() {
        let folder = tempfile::tempdir().unwrap();
        let (source, destination) = (folder.path().join("new"), folder.path().join("service.exe"));
        std::fs::write(&source, "v2").unwrap();
        std::fs::write(folder.path().join("service.exe.old"), "stale").unwrap();

        copy_replacing(&source, &destination, &|from, to| std::fs::copy(from, to)).unwrap();

        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "v2");
        assert!(!folder.path().join("service.exe.old").exists());
    }

    #[test]
    fn a_failure_with_no_existing_destination_is_reported() {
        let folder = tempfile::tempdir().unwrap();
        let failing = |_: &Path, _: &Path| -> io::Result<u64> { Err(io::Error::new(io::ErrorKind::PermissionDenied, "no")) };

        let outcome = copy_replacing(&folder.path().join("new"), &folder.path().join("service.exe"), &failing);

        assert!(outcome.is_err());
    }

    #[test]
    fn when_the_second_copy_fails_too_the_original_comes_back() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("service.exe");
        std::fs::write(&destination, "v1").unwrap();
        let failing = |_: &Path, _: &Path| -> io::Result<u64> { Err(io::Error::new(io::ErrorKind::PermissionDenied, "no")) };

        let outcome = copy_replacing(&folder.path().join("new"), &destination, &failing);

        assert!(outcome.is_err());
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "v1");
        assert!(!folder.path().join("service.exe.old").exists());
    }
}

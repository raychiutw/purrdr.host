//! 資料夾上傳的存取規則(raychiutw/purrdr.host#174):純字串判斷，POSIX 與 Windows 路徑格式都能在任一平台測試。
//!
//! 這是安全邊界:資料夾必須先解析 symlink(`folder_upload` 做)再交給這裡;這裡只看路徑段落。

use crate::host_files::{folded, is_excluded_text, segments_contain};

/// POSIX 系統目錄(第一段,折疊後;macOS 的檔案系統不分大小寫，所以大小寫都擋)。
const POSIX_SYSTEM_ROOTS: &[&str] = &[
    "etc", "usr", "bin", "sbin", "lib", "lib32", "lib64", "libexec", "boot", "dev", "proc", "sys", "run", "system", "library", "var",
];

/// Windows 系統目錄(磁碟機根目錄底下的第一段,折疊後)。
const WINDOWS_SYSTEM_ROOTS: &[&str] = &[
    "windows",
    "windows.old",
    "program files",
    "program files (x86)",
    "programdata",
    "$recycle.bin",
    "system volume information",
    "recovery",
    "boot",
];

/// 任何位置連續出現就拒絕的敏感位置(憑證與排除清單之外):會在登入、啟動或 git 操作時被執行的地方。
const SENSITIVE_LOCATIONS: &[&str] = &[
    ".git/hooks",
    "Library/LaunchAgents",
    "Library/LaunchDaemons",
    ".config/autostart",
    ".config/systemd",
    "AppData/Roaming/Microsoft/Windows/Start Menu",
    "ProgramData/Microsoft/Windows/Start Menu",
];

/// 不分資料夾都拒絕的檔名:登入時會被 shell 或桌面執行、影響工具行為(git 的 credential helper)或授權登入的檔案。
const SENSITIVE_FILE_NAMES: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
    ".xprofile",
    ".xsessionrc",
    ".gitconfig",
    "authorized_keys",
    "authorized_keys2",
];

/// 以 `/` 與 `\` 切段(略過空段),折疊後比對。
fn folded_segments(path: &str) -> Vec<String> {
    path.split(['/', '\\']).filter(|segment| !segment.is_empty()).map(folded).collect()
}

/// 目標資料夾是否一律拒絕寫入:系統目錄、排除清單(憑證、`.env`、`.git/config` 等)與其他敏感位置。
/// `path` 必須已解析 symlink;`windows` 決定系統目錄用哪一組(測試可在任一平台指定)。
pub fn is_denied_folder(path: &str, windows: bool) -> bool {
    let mut segments = folded_segments(path);
    if windows && segments.first().is_some_and(|first| is_drive(first)) {
        segments.remove(0);
    }
    // 根目錄本身也不行。
    let Some(first) = segments.first() else { return true };
    let is_system = if windows {
        WINDOWS_SYSTEM_ROOTS.contains(&first.as_str())
    } else {
        is_posix_system(&segments)
    };
    is_system || is_excluded_text(path) || SENSITIVE_LOCATIONS.iter().any(|location| segments_contain(&segments, location))
}

fn is_drive(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// macOS 的 `/var`、`/tmp` 其實在 `/private` 底下:`/private/etc`、`/private/var`(除了暫存的 `/private/var/folders`)算系統目錄。
fn is_posix_system(segments: &[String]) -> bool {
    let names: Vec<&str> = segments.iter().map(String::as_str).collect();
    match names.as_slice() {
        // 使用者暫存區(macOS 的 TMPDIR)不是系統目錄。
        ["var", "folders", ..] | ["private", "var", "folders", ..] => false,
        ["private", "etc" | "var", ..] => true,
        [first, ..] => POSIX_SYSTEM_ROOTS.contains(first),
        [] => true,
    }
}

/// 檔名不合格的原因。
#[derive(Debug, PartialEq, Eq)]
pub enum NameProblem {
    /// 含路徑分隔、`..` 或空的。
    Invalid,
    /// 主機的系統不收:控制字元、太長，或(Windows)不能用的名稱。
    Unusable,
    /// 檔名本身是敏感檔(排除清單、登入時會執行的 rc 檔等)。
    Sensitive,
}

/// 檔名的上限(bytes):留空間給衝突改名的 ` (n)`,檔案系統的上限通常是 255。
pub const MAXIMUM_NAME_BYTES: usize = 200;

/// 檢查檔名;`folder` 是已解析的目標資料夾(`.git/config` 這類要連資料夾一起看)。
pub fn check_file_name(folder: &str, name: &str, windows: bool) -> Result<(), NameProblem> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err(NameProblem::Invalid);
    }
    if name.len() > MAXIMUM_NAME_BYTES || !is_usable_name(name, windows) {
        return Err(NameProblem::Unusable);
    }
    if name.contains("..") {
        return Err(NameProblem::Invalid);
    }
    let folded_name = folded(name);
    if SENSITIVE_FILE_NAMES.contains(&folded_name.as_str()) || is_excluded_text(&format!("{folder}/{name}")) {
        return Err(NameProblem::Sensitive);
    }
    Ok(())
}

/// 主機的系統收不收這個名稱;各系統都不收的(空的、含 `/`)另外看。
pub(crate) fn is_usable_name(name: &str, windows: bool) -> bool {
    !name.chars().any(char::is_control) && (!windows || is_windows_file_name(name))
}

/// 同 [`is_usable_name`] 的相反,但不管結尾的點與空白。
pub(crate) fn is_impossible_name(name: &str, windows: bool) -> bool {
    !is_usable_name(name.trim_end_matches(['.', ' ']), windows)
}

/// Windows 的檔名限制:保留字元、保留裝置名稱(含副檔名)、結尾的點或空白。
fn is_windows_file_name(name: &str) -> bool {
    if name.contains([':', '<', '>', '|', '?', '*', '"']) || name.ends_with(['.', ' ']) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_lowercase();
    let is_numbered = |prefix: &str| {
        let mut rest = stem.strip_prefix(prefix).unwrap_or_default().chars();
        matches!((rest.next(), rest.next()), (Some('1'..='9' | '¹' | '²' | '³'), None))
    };
    !(matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") || is_numbered("com") || is_numbered("lpt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_system_folders_are_denied() {
        for path in [
            "/",
            "/etc",
            "/etc/ssh",
            "/usr",
            "/usr/local/bin",
            "/bin",
            "/sbin",
            "/System",
            "/System/Library/x",
            "/Library",
            "/Library/LaunchDaemons",
            "/var",
            "/var/log",
            "/private/etc",
            "/private/var/db",
            "/boot",
            "/dev",
            "/proc",
            "/sys",
            "/lib",
            "/lib64",
            "/run",
            "/ETC",
            "/Usr/bin",
        ] {
            assert!(is_denied_folder(path, false), "{path}");
        }
    }

    #[test]
    fn posix_user_and_temporary_folders_are_allowed() {
        for path in [
            "/Users/ray/Documents",
            "/home/ray/projects",
            "/tmp/x",
            "/private/tmp/x",
            "/var/folders/ab/cd/T/x",
            "/private/var/folders/ab/T",
            "/opt/app",
            "/Volumes/Backup/files",
            "/mnt/data",
            "/srv/www",
            "/Users/ray/Library/Mobile Documents",
            "/home/ray/usr/bin",
            "/home/ray/etc",
        ] {
            assert!(!is_denied_folder(path, false), "{path}");
        }
    }

    #[test]
    fn windows_system_folders_are_denied_in_any_case_and_on_any_drive() {
        for path in [
            r"C:\",
            r"C:\Windows",
            r"c:\windows\system32",
            r"C:/Windows/Temp",
            r"D:\Windows",
            r"C:\Program Files",
            r"C:\Program Files (x86)\App",
            r"C:\ProgramData",
            r"C:\$Recycle.Bin",
            r"C:\System Volume Information",
            r"E:\",
            r"C:\Recovery",
            r"C:\PROGRAM FILES\x",
        ] {
            assert!(is_denied_folder(path, true), "{path}");
        }
    }

    #[test]
    fn windows_user_folders_are_allowed() {
        for path in [
            r"C:\Users\ray\Documents",
            r"D:\Projects\app",
            r"C:\Users\ray\Desktop",
            r"C:\Windows2\x",
            r"C:\Users\ray\Windows",
        ] {
            assert!(!is_denied_folder(path, true), "{path}");
        }
    }

    #[test]
    fn credential_and_sensitive_folders_are_denied_on_both_platforms() {
        for path in [
            "/Users/ray/.ssh",
            "/Users/ray/.ssh/keys",
            "/home/ray/.gnupg",
            "/home/ray/.aws",
            "/home/ray/.aws/cli",
            "/Users/ray/.kube",
            "/Users/ray/.config/gh",
            "/Users/ray/code/repo/.git/config",
            "/Users/ray/code/repo/.git/hooks",
            "/Users/ray/Library/LaunchAgents",
            "/Users/ray/Library/Keychains",
            "/home/ray/.config/autostart",
            "/home/ray/.config/systemd/user",
            "/Users/ray/.purrdr/host-service/devices",
            "/Users/ray/.SSH",
        ] {
            assert!(is_denied_folder(path, false), "{path}");
        }
        for path in [
            r"C:\Users\ray\.ssh",
            r"C:\Users\ray\.aws\x",
            r"C:\Users\ray\.gnupg",
            r"C:\Users\ray\AppData\Roaming\Microsoft\Credentials",
            r"C:\Users\ray\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup",
            r"C:\Users\ray\repo\.git\hooks",
            r"C:\Users\ray\.SSH",
        ] {
            assert!(is_denied_folder(path, true), "{path}");
        }
    }

    #[test]
    fn ordinary_folders_that_merely_resemble_sensitive_names_are_allowed() {
        for path in [
            "/Users/ray/ssh",
            "/Users/ray/my.ssh",
            "/Users/ray/.sshd",
            "/Users/ray/aws",
            "/Users/ray/code/.github",
            "/Users/ray/code/git/config",
        ] {
            assert!(!is_denied_folder(path, false), "{path}");
        }
    }

    #[test]
    fn plain_file_names_are_accepted() {
        for name in [
            "notes.txt",
            "photo (1).jpg",
            "報告 final.pdf",
            "a",
            ".hidden",
            "archive.tar.gz",
            "x y z",
            "名稱.md",
        ] {
            assert_eq!(check_file_name("/Users/ray/Documents", name, false), Ok(()), "{name}");
            assert_eq!(check_file_name(r"C:\Users\ray\Documents", name, true), Ok(()), "{name}");
        }
    }

    #[test]
    fn names_with_separators_dot_dot_controls_or_excess_length_are_invalid() {
        let too_long = "x".repeat(MAXIMUM_NAME_BYTES + 1);
        let invalid = [
            "",
            ".",
            "..",
            "a/b",
            r"a\b",
            "../a",
            "a/..",
            "a..b",
            "...",
            "a\0b",
            "a\nb",
            "a\tb",
            "\u{7f}",
            "/abs",
            r"C:\x",
            too_long.as_str(),
        ];
        for name in invalid {
            let is_unusable = name == too_long || name.chars().any(char::is_control);
            let problem = if is_unusable { NameProblem::Unusable } else { NameProblem::Invalid };
            assert_eq!(check_file_name("/Users/ray/Documents", name, false).as_ref(), Err(&problem), "{name:?}");
            let on_windows = if name == "..." { NameProblem::Unusable } else { problem };
            assert_eq!(check_file_name(r"C:\Users\ray\Documents", name, true), Err(on_windows), "{name:?}");
        }
        assert_eq!(check_file_name("/Users/ray", &"x".repeat(MAXIMUM_NAME_BYTES), false), Ok(()));
    }

    #[test]
    fn windows_only_invalid_names() {
        for name in [
            "CON",
            "con.txt",
            "NUL",
            "aux",
            "COM1",
            "lpt9.log",
            "COM¹",
            "lpt³.log",
            "CONIN$",
            "conout$.txt",
            "a:b",
            "a:stream",
            "trailing.",
            "trailing ",
            "trailing..",
            "a<b",
            "a>b",
            "a|b",
            "a?b",
            "a*b",
            "a\"b",
        ] {
            assert_eq!(check_file_name(r"C:\Users\ray", name, true), Err(NameProblem::Unusable), "{name}");
        }
        // POSIX 上這些都是合法檔名。
        for name in ["CON", "con.txt", "a:b", "trailing.", "a<b"] {
            assert_eq!(check_file_name("/Users/ray", name, false), Ok(()), "{name}");
        }
        assert_eq!(check_file_name(r"C:\Users\ray", "console.txt", true), Ok(()));
        assert_eq!(check_file_name(r"C:\Users\ray", "COM10", true), Ok(()));
    }

    #[test]
    fn sensitive_file_names_are_refused_anywhere() {
        for name in [
            ".env",
            ".ENV",
            ".env.local",
            ".env.production",
            ".npmrc",
            ".pypirc",
            ".netrc",
            ".git-credentials",
            ".vault-token",
            ".bash_history",
            ".zsh_history",
            ".bashrc",
            ".bash_profile",
            ".bash_login",
            ".profile",
            ".zshrc",
            ".zshenv",
            ".zprofile",
            ".zlogin",
            ".gitconfig",
            "authorized_keys",
            ".xprofile",
        ] {
            assert_eq!(check_file_name("/Users/ray/Documents", name, false), Err(NameProblem::Sensitive), "{name}");
            assert_eq!(check_file_name(r"C:\Users\ray\Documents", name, true), Err(NameProblem::Sensitive), "{name}");
        }
    }

    #[test]
    fn names_are_sensitive_together_with_their_folder() {
        assert_eq!(check_file_name("/Users/ray/repo/.git", "config", false), Err(NameProblem::Sensitive));
        assert_eq!(check_file_name(r"C:\Users\ray\repo\.git", "CONFIG", true), Err(NameProblem::Sensitive));
        assert_eq!(check_file_name("/Users/ray/.codex", "auth.json", false), Err(NameProblem::Sensitive));
        assert_eq!(check_file_name("/Users/ray/.claude", ".credentials.json", false), Err(NameProblem::Sensitive));
        assert_eq!(check_file_name("/Users/ray", ".claude.json", false), Err(NameProblem::Sensitive));
        assert_eq!(check_file_name("/Users/ray/repo", "config", false), Ok(()));
        assert_eq!(check_file_name("/Users/ray/Documents", "auth.json", false), Ok(()));
    }

    #[test]
    fn names_that_look_sensitive_but_are_not_are_accepted() {
        for name in ["env", "x.env", ".environment", "profile", "bashrc", "my.npmrc.txt", "envrc"] {
            assert_eq!(check_file_name("/Users/ray/Documents", name, false), Ok(()), "{name}");
        }
    }
}

//! 找使用者裝的 CLI(codex、claude):PATH 與常見的安裝位置。

use std::path::{Path, PathBuf};

/// 依序找 PATH 與常見的安裝位置(自動啟動時 PATH 只有系統目錄)的 `name`;Windows 是 `name.exe`／`name.cmd`。
pub(crate) fn locate(name: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), format!("{name}.cmd")]
    } else {
        vec![name.to_owned()]
    };
    search_directories()
        .iter()
        .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
        .find(|candidate| candidate.is_file())
}

/// PATH 加上常見的安裝位置:Homebrew、`/usr/local/bin`、`~/.local/bin`、npm 的全域位置、`~/bin`;
/// Windows 是 `%APPDATA%\npm`。
fn search_directories() -> Vec<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut directories: Vec<PathBuf> = variable("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    if cfg!(windows) {
        directories.extend(variable("APPDATA").map(|app_data| Path::new(&app_data).join("npm")));
    } else {
        directories.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
        if let Some(home) = variable("HOME") {
            let home = Path::new(&home);
            directories.extend([home.join(".local/bin"), home.join(".npm-global/bin"), home.join("bin")]);
        }
    }
    directories
}

/// 子程序的 PATH:codex 所在的資料夾優先，再接 PATH 與常見的安裝位置。npm 裝的 codex 是 `#!/usr/bin/env node`,
/// 背景服務的 PATH 只有系統目錄時也要找得到 node(app 經 SSH 時以 `HerdrCommand.pathPrefix` 補)。
pub(crate) fn child_path(program: &Path) -> std::ffi::OsString {
    let directories = program.parent().map(Path::to_path_buf).into_iter().chain(search_directories());
    std::env::join_paths(directories).unwrap_or_default()
}

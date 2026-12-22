//! 主機檔案管理的允許根目錄(raychiutw/purrdr.host#297、ADR-0031):主機服務資料夾裡的 `file-roots.json`,**只能在主機上**以
//! `purrdr file-roots add|remove|list` 改,協定裡沒有任何訊息能動它(手機被盜時別人不能擴大範圍)。
//!
//! 沒有設定檔等於預設:只有使用者家目錄(Windows 為使用者資料夾),預設值在讀取時計算。檔案讀不懂時不放行任何根目錄(fail closed)。
//! 根目錄落在排除清單內(`host_files::is_excluded`)或在主機服務資料夾內時,`add` 拒絕。

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::host_files;

const ROOTS_FILE: &str = "file-roots.json";

#[derive(Debug, Serialize, Deserialize)]
struct StoredRoots {
    roots: Vec<String>,
}

/// 一個允許的根目錄(已解析 symlink 的實際路徑)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedRoot {
    pub path: PathBuf,
    /// 是預設根目錄(家目錄),不是使用者另外加的。
    pub is_default: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RootError {
    /// 不是乾淨的絕對路徑。
    InvalidPath,
    /// 不存在或不是資料夾。
    NotADirectory,
    /// 在排除清單(SSH 金鑰、憑證、Purrdr 資料夾…)或主機服務資料夾內。
    Excluded,
    /// `remove` 的路徑不在清單內。
    NotListed,
    Unreadable(PathBuf),
    Storage(String),
}

impl std::fmt::Display for RootError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RootError::InvalidPath => formatter.write_str("the path must be an absolute path without control characters, . or .. segments"),
            RootError::NotADirectory => formatter.write_str("the path does not exist or is not a folder"),
            RootError::Excluded => {
                formatter.write_str("the path is in a protected location (SSH keys, credentials, Purrdr data…) and cannot be an allowed root")
            }
            RootError::NotListed => formatter.write_str("the path is not an allowed root; run `purrdr file-roots list`"),
            RootError::Unreadable(file) => write!(
                formatter,
                "{} cannot be read as the allowed roots; fix it, or delete it to go back to the default (your home folder)",
                file.display()
            ),
            RootError::Storage(message) => write!(formatter, "cannot save the allowed roots: {message}"),
        }
    }
}

/// 目前允許的根目錄(依設定順序)。沒有設定檔時是預設根目錄;檔案讀不懂時是空的。不存在的根目錄略過。
pub fn load(state_directory: &Path, home: Option<&Path>) -> Vec<AllowedRoot> {
    let default = home.and_then(host_files::resolve);
    let configured = match read_stored(state_directory) {
        Stored::Missing => return default.map(|path| AllowedRoot { path, is_default: true }).into_iter().collect(),
        Stored::Unreadable => return Vec::new(),
        Stored::Roots(roots) => roots,
    };
    let mut roots: Vec<AllowedRoot> = Vec::new();
    for text in configured {
        let Some(path) = host_files::resolve(Path::new(&text)).filter(|path| path.is_dir()) else {
            continue;
        };
        if roots.iter().any(|root| same_path(&root.path, &path)) {
            continue;
        }
        let is_default = default.as_deref().is_some_and(|default| same_path(default, &path));
        roots.push(AllowedRoot { path, is_default });
    }
    roots
}

pub fn check_readable(state_directory: &Path) -> Result<(), RootError> {
    match read_stored(state_directory) {
        Stored::Unreadable => Err(RootError::Unreadable(state_directory.join(ROOTS_FILE))),
        Stored::Missing | Stored::Roots(_) => Ok(()),
    }
}

/// 加一個根目錄;回實際存下的路徑(已解析 symlink)。已在清單內時不重複。
pub fn add(state_directory: &Path, home: Option<&Path>, requested: &str) -> Result<PathBuf, RootError> {
    if !host_files::is_plain_absolute(requested) {
        return Err(RootError::InvalidPath);
    }
    let resolved = host_files::resolve(Path::new(requested))
        .filter(|path| path.is_dir())
        .ok_or(RootError::NotADirectory)?;
    let state = host_files::resolve(state_directory).unwrap_or_else(|| state_directory.to_owned());
    let forbidden = |path: &Path| host_files::is_excluded(path) || host_files::is_under_or_same(path, &state);
    if forbidden(Path::new(requested)) || forbidden(&resolved) {
        return Err(RootError::Excluded);
    }
    let mut roots = current_paths(state_directory, home)?;
    if !roots.iter().any(|root| same_path(root, &resolved)) {
        roots.push(resolved.clone());
    }
    save(state_directory, &roots)?;
    Ok(resolved)
}

/// 移除一個根目錄(預設的家目錄也能移除;全部移除後沒有任何路徑可管理)。
pub fn remove(state_directory: &Path, home: Option<&Path>, requested: &str) -> Result<PathBuf, RootError> {
    if !host_files::is_plain_absolute(requested) {
        return Err(RootError::InvalidPath);
    }
    // 路徑已不存在(資料夾被刪了)時也要能移除:用原樣的寫法比對。
    let target = host_files::resolve(Path::new(requested)).unwrap_or_else(|| PathBuf::from(requested));
    let roots = current_paths(state_directory, home)?;
    let Some(index) = roots.iter().position(|root| same_path(root, &target) || same_path(root, Path::new(requested))) else {
        return Err(RootError::NotListed);
    };
    let mut remaining = roots;
    let removed = remaining.remove(index);
    save(state_directory, &remaining)?;
    Ok(removed)
}

/// 設定檔裡的清單(沒有設定檔時是預設根目錄);改清單時以它為基準。
fn current_paths(state_directory: &Path, home: Option<&Path>) -> Result<Vec<PathBuf>, RootError> {
    Ok(match read_stored(state_directory) {
        Stored::Missing => home.and_then(host_files::resolve).into_iter().collect(),
        Stored::Unreadable => return Err(RootError::Unreadable(state_directory.join(ROOTS_FILE))),
        Stored::Roots(roots) => roots.into_iter().map(PathBuf::from).collect(),
    })
}

enum Stored {
    Missing,
    Unreadable,
    Roots(Vec<String>),
}

fn read_stored(state_directory: &Path) -> Stored {
    match std::fs::read(state_directory.join(ROOTS_FILE)) {
        Ok(saved) => serde_json::from_slice::<StoredRoots>(&saved).map_or(Stored::Unreadable, |stored| Stored::Roots(stored.roots)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Stored::Missing,
        Err(_) => Stored::Unreadable,
    }
}

fn save(state_directory: &Path, roots: &[PathBuf]) -> Result<(), RootError> {
    let stored = StoredRoots {
        roots: roots.iter().map(|root| root.to_string_lossy().into_owned()).collect(),
    };
    let contents = serde_json::to_vec_pretty(&stored).map_err(|error| RootError::Storage(error.to_string()))?;
    crate::device_store::create_private_directory(state_directory).map_err(|error| RootError::Storage(error.to_string()))?;
    crate::atomic_file::write_atomically(&state_directory.join(ROOTS_FILE), &contents).map_err(|error| RootError::Storage(error.to_string()))
}

fn same_path(left: &Path, right: &Path) -> bool {
    host_files::is_under_or_same(left, right) && host_files::is_under_or_same(right, left)
}

/// 給 app 看的一行設定指令範例(路徑是佔位文字)。
pub fn add_command_example() -> &'static str {
    if cfg!(windows) {
        "purrdr file-roots add D:\\"
    } else {
        "purrdr file-roots add /path/to/folder"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _temporary: tempfile::TempDir,
        home: PathBuf,
        state: PathBuf,
    }

    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let base = host_files::resolve(temporary.path()).unwrap();
        let (home, state) = (base.join("home"), base.join("state"));
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&state).unwrap();
        Fixture {
            _temporary: temporary,
            home,
            state,
        }
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn without_a_file_the_only_root_is_the_home_directory() {
        let fixture = fixture();

        let roots = load(&fixture.state, Some(&fixture.home));

        assert_eq!(
            roots,
            [AllowedRoot {
                path: fixture.home.clone(),
                is_default: true
            }]
        );
    }

    #[test]
    fn adding_a_root_keeps_the_default_and_survives_a_reload() {
        let fixture = fixture();
        let data = fixture.home.parent().unwrap().join("data");
        std::fs::create_dir(&data).unwrap();

        let added = add(&fixture.state, Some(&fixture.home), text(&data)).unwrap();
        let again = add(&fixture.state, Some(&fixture.home), text(&data)).unwrap();

        assert_eq!(added, data);
        assert_eq!(again, data);
        assert_eq!(
            load(&fixture.state, Some(&fixture.home)),
            [
                AllowedRoot {
                    path: fixture.home.clone(),
                    is_default: true
                },
                AllowedRoot { path: data, is_default: false }
            ]
        );
    }

    #[test]
    fn removing_the_default_root_leaves_nothing_allowed() {
        let fixture = fixture();

        remove(&fixture.state, Some(&fixture.home), text(&fixture.home)).unwrap();

        assert!(load(&fixture.state, Some(&fixture.home)).is_empty());
        assert_eq!(remove(&fixture.state, Some(&fixture.home), text(&fixture.home)), Err(RootError::NotListed));
    }

    #[test]
    fn a_root_in_the_exclusion_list_or_the_state_directory_is_refused() {
        let fixture = fixture();
        let ssh = fixture.home.join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        let inside_ssh = ssh.join("keys");
        std::fs::create_dir(&inside_ssh).unwrap();

        assert_eq!(add(&fixture.state, Some(&fixture.home), text(&ssh)), Err(RootError::Excluded));
        assert_eq!(add(&fixture.state, Some(&fixture.home), text(&inside_ssh)), Err(RootError::Excluded));
        assert_eq!(add(&fixture.state, Some(&fixture.home), text(&fixture.state)), Err(RootError::Excluded));
        assert!(!fixture.state.join(ROOTS_FILE).exists(), "拒絕時不寫設定檔");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_an_excluded_folder_is_refused() {
        let fixture = fixture();
        let ssh = fixture.home.join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        let link = fixture.home.join("innocent");
        std::os::unix::fs::symlink(&ssh, &link).unwrap();

        assert_eq!(add(&fixture.state, Some(&fixture.home), text(&link)), Err(RootError::Excluded));
    }

    #[test]
    fn invalid_or_missing_paths_are_refused() {
        let fixture = fixture();
        let file = fixture.home.join("a.txt");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(add(&fixture.state, Some(&fixture.home), "relative/path"), Err(RootError::InvalidPath));
        assert_eq!(
            add(&fixture.state, Some(&fixture.home), &format!("{}/../home", text(&fixture.home))),
            Err(RootError::InvalidPath)
        );
        assert_eq!(
            add(&fixture.state, Some(&fixture.home), text(&fixture.home.join("missing"))),
            Err(RootError::NotADirectory)
        );
        assert_eq!(add(&fixture.state, Some(&fixture.home), text(&file)), Err(RootError::NotADirectory));
    }

    #[test]
    fn an_unreadable_settings_file_allows_nothing() {
        let fixture = fixture();
        std::fs::write(fixture.state.join(ROOTS_FILE), "not json").unwrap();

        assert!(load(&fixture.state, Some(&fixture.home)).is_empty());
    }

    #[test]
    fn a_root_that_no_longer_exists_is_skipped_but_can_still_be_removed() {
        let fixture = fixture();
        let data = fixture.home.parent().unwrap().join("data");
        std::fs::create_dir(&data).unwrap();
        add(&fixture.state, Some(&fixture.home), text(&data)).unwrap();
        std::fs::remove_dir(&data).unwrap();

        assert_eq!(load(&fixture.state, Some(&fixture.home)).len(), 1);
        assert!(remove(&fixture.state, Some(&fixture.home), text(&data)).is_ok());
    }

    #[test]
    fn an_unreadable_settings_file_is_never_overwritten() {
        let fixture = fixture();
        let project = fixture.home.join("project");
        std::fs::create_dir(&project).unwrap();
        let file = fixture.state.join(ROOTS_FILE);
        let damaged = r#"{"roots":["/srv/a","/srv/b"],}"#;
        std::fs::write(&file, damaged).unwrap();

        let added = add(&fixture.state, Some(&fixture.home), text(&project));
        let removed = remove(&fixture.state, Some(&fixture.home), text(&project));

        assert_eq!(added, Err(RootError::Unreadable(file.clone())));
        assert_eq!(removed, Err(RootError::Unreadable(file.clone())));
        assert_eq!(check_readable(&fixture.state), Err(RootError::Unreadable(file.clone())));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), damaged);
    }
}

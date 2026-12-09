//! 主機檔案管理的範圍核心(raychiutw/purrdr.host#297、ADR-0031):`files.*` 所有訊息(#298–#302)共用的**單一入口**。
//!
//! 一條路徑要先過這裡才能碰檔案系統:
//! 1. 正規化:絕對路徑、折掉 `.` 與 `..`(只在文字上折,之後操作的一律是解析後的實際路徑,不是請求的寫法)。
//! 2. 解析:找到最深的既有祖先,解析 symlink(Windows 含 junction、8.3 短名),不存在的尾段接回去(給 mkdir、rename、新增檔案用)。
//! 3. 比對:實際路徑必須在某個允許根目錄內(`OutOfScope`),且不在排除清單與主機服務資料夾內。
//!    排除清單與主機取檔共用同一份(`host_files::is_excluded`);排除與不存在對外同碼(`NotFound`),不洩漏排除項目存在。
//! 4. 開檔後再核對(`open_file`、`verify_handle`):以 handle 的實際路徑重做第 3 步,檢查與開檔之間被換成 symlink 也讀不到外面。

use std::ffi::OsString;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::file_roots;
use crate::host_files;

/// 路徑被拒的原因(對外各對應一個穩定的錯誤碼)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeError {
    /// 不是絕對路徑或含控制字元(`invalid_message`)。
    InvalidPath,
    /// 不在任何允許的根目錄內(`files_out_of_scope`)。
    OutOfScope,
    /// 不存在,或在排除清單內(`files_not_found`,兩者對外同碼)。
    NotFound,
    /// 作業系統拒絕(`files_permission_denied`)。
    PermissionDenied,
}

/// 通過範圍檢查的路徑:`resolved` 是解析 symlink 後的實際路徑,之後的檔案操作一律用它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedPath {
    pub resolved: PathBuf,
    /// 解析當下這個路徑已存在(不存在時 `resolved` 是既有祖先加上尚未建立的尾段)。
    pub exists: bool,
}

#[derive(Debug, Clone)]
pub struct FileScope {
    roots: Vec<PathBuf>,
    state_directory: PathBuf,
}

impl FileScope {
    /// `roots` 各自解析 symlink(解析不了的略過);`state_directory` 是主機服務資料夾(一律不可碰)。
    pub fn new(roots: Vec<PathBuf>, state_directory: &Path) -> Self {
        FileScope {
            roots: roots.iter().filter_map(|root| host_files::resolve(root)).collect(),
            state_directory: host_files::resolve(state_directory).unwrap_or_else(|| state_directory.to_owned()),
        }
    }

    /// 依主機上設定的允許根目錄(沒設定就是預設的家目錄)建立;每個請求重新讀,主機上改了馬上生效。
    pub fn load(state_directory: &Path, home: Option<&Path>) -> Self {
        let roots = file_roots::load(state_directory, home).into_iter().map(|root| root.path).collect();
        FileScope::new(roots, state_directory)
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// `resolved` 就是某個允許根目錄本身(刪除、搬走根目錄要拒絕)。
    pub fn is_root(&self, resolved: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| host_files::is_under_or_same(resolved, root) && host_files::is_under_or_same(root, resolved))
    }

    /// 正規化、解析、比對。路徑可以還不存在(`exists` 為 false)。
    pub fn resolve(&self, requested: &str) -> Result<ScopedPath, ScopeError> {
        let normalized = normalize(requested).ok_or(ScopeError::InvalidPath)?;
        if self.is_forbidden(&normalized) {
            return Err(ScopeError::NotFound);
        }
        let mut existing = normalized;
        let mut tail: Vec<OsString> = Vec::new();
        loop {
            match std::fs::symlink_metadata(&existing) {
                Ok(_) => break,
                Err(error) if error.kind() == ErrorKind::PermissionDenied => return Err(ScopeError::PermissionDenied),
                Err(_) => match (existing.file_name().map(OsString::from), existing.parent().map(Path::to_owned)) {
                    (Some(name), Some(parent)) => {
                        tail.push(name);
                        existing = parent;
                    }
                    _ => return Err(ScopeError::NotFound),
                },
            }
        }
        // symlink 迴圈或指向不存在的目標也在這裡失敗,對外當成不存在。
        let canonical = std::fs::canonicalize(&existing).map_err(|error| match error.kind() {
            ErrorKind::PermissionDenied => ScopeError::PermissionDenied,
            _ => ScopeError::NotFound,
        })?;
        let mut resolved = host_files::without_verbatim_prefix(&canonical).ok_or(ScopeError::OutOfScope)?;
        let exists = tail.is_empty();
        resolved.extend(tail.iter().rev());
        self.check_resolved(&resolved)?;
        Ok(ScopedPath { resolved, exists })
    }

    /// 同 `resolve`,但路徑必須已存在。
    pub fn resolve_existing(&self, requested: &str) -> Result<ScopedPath, ScopeError> {
        let scoped = self.resolve(requested)?;
        if scoped.exists { Ok(scoped) } else { Err(ScopeError::NotFound) }
    }

    /// 已解析的實際路徑:在某個允許根目錄內,且不在排除清單與主機服務資料夾內。
    pub fn check_resolved(&self, actual: &Path) -> Result<(), ScopeError> {
        if !self.roots.iter().any(|root| host_files::is_under_or_same(actual, root)) {
            return Err(ScopeError::OutOfScope);
        }
        if self.is_forbidden(actual) {
            return Err(ScopeError::NotFound);
        }
        Ok(())
    }

    /// 開啟一般檔案(唯讀、不跟隨最後一段的 symlink),開檔後以 handle 的實際路徑再核對一次。
    pub fn open_file(&self, scoped: &ScopedPath) -> Result<File, ScopeError> {
        let file = host_files::open_without_following(&scoped.resolved).map_err(|error| match error.kind() {
            ErrorKind::PermissionDenied => ScopeError::PermissionDenied,
            ErrorKind::NotFound => ScopeError::NotFound,
            // 解析之後被換成 symlink(`O_NOFOLLOW` 失敗)等:當成範圍外。
            _ => ScopeError::OutOfScope,
        })?;
        let actual = self.verify_handle(&file)?;
        if host_files::is_under_or_same(&actual, &scoped.resolved) && host_files::is_under_or_same(&scoped.resolved, &actual) {
            Ok(file)
        } else {
            Err(ScopeError::OutOfScope)
        }
    }

    /// 開檔後的核對:handle 實際指向的路徑仍在範圍內、不在排除清單。回實際路徑。
    pub fn verify_handle(&self, file: &File) -> Result<PathBuf, ScopeError> {
        use filepath::FilePath;
        let actual = file
            .path()
            .ok()
            .and_then(|actual| host_files::without_verbatim_prefix(&actual))
            .ok_or(ScopeError::OutOfScope)?;
        self.check_resolved(&actual)?;
        Ok(actual)
    }

    /// 列資料夾時一個子項目是否可見:連結本身與解析後的目標都要在範圍內、不在排除清單。可見時回解析後的實際路徑。
    pub fn visible_child(&self, parent: &Path, name: &str) -> Option<PathBuf> {
        let child = parent.join(name);
        if self.is_forbidden(&child) {
            return None;
        }
        let target = host_files::resolve(&child)?;
        self.check_resolved(&target).ok().map(|()| target)
    }

    fn is_forbidden(&self, path: &Path) -> bool {
        host_files::is_excluded(path) || host_files::is_under_or_same(path, &self.state_directory)
    }
}

/// 文字上的正規化:折掉 `.` 與 `..`(超過根目錄的 `..` 停在根目錄)。不是絕對路徑或含控制字元時 `None`。
pub fn normalize(requested: &str) -> Option<PathBuf> {
    if !host_files::is_absolute_form(requested) {
        return None;
    }
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let (prefix, rest) = if cfg!(windows) {
        (format!("{}\\", &requested[..2]), &requested[3..])
    } else {
        ("/".to_owned(), &requested[1..])
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in rest.split(separators) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            name => segments.push(name),
        }
    }
    let mut path = PathBuf::from(prefix);
    path.extend(segments);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 暫存資料夾裡的根目錄 `home`,旁邊有 `outside`(範圍外)與 `state`(主機服務資料夾)。
    struct Fixture {
        _temporary: tempfile::TempDir,
        home: PathBuf,
        outside: PathBuf,
        scope: FileScope,
    }

    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let base = host_files::resolve(temporary.path()).unwrap();
        let home = base.join("home");
        let outside = base.join("outside");
        let state = base.join("state");
        for directory in [&home, &outside, &state] {
            std::fs::create_dir(directory).unwrap();
        }
        let scope = FileScope::new(vec![home.clone()], &state);
        Fixture {
            _temporary: temporary,
            home,
            outside,
            scope,
        }
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn a_file_inside_a_root_resolves_to_its_real_path() {
        let fixture = fixture();
        let file = fixture.home.join("notes.md");
        std::fs::write(&file, "x").unwrap();

        let scoped = fixture.scope.resolve_existing(text(&file)).unwrap();

        assert_eq!(scoped, ScopedPath { resolved: file, exists: true });
    }

    #[test]
    fn relative_paths_and_control_characters_are_invalid() {
        let fixture = fixture();

        assert_eq!(fixture.scope.resolve("notes.md"), Err(ScopeError::InvalidPath));
        assert_eq!(fixture.scope.resolve("../notes.md"), Err(ScopeError::InvalidPath));
        let with_newline = format!("{}\nx", text(&fixture.home));
        assert_eq!(fixture.scope.resolve(&with_newline), Err(ScopeError::InvalidPath));
    }

    #[test]
    fn dot_dot_that_escapes_the_root_is_out_of_scope_and_inside_is_folded() {
        let fixture = fixture();
        std::fs::create_dir(fixture.home.join("a")).unwrap();
        std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();

        let escaping = format!("{}/a/../../outside/secret.txt", text(&fixture.home));
        let folded = format!("{}/a/../b", text(&fixture.home));

        assert_eq!(fixture.scope.resolve(&escaping), Err(ScopeError::OutOfScope));
        assert_eq!(fixture.scope.resolve(&folded).unwrap().resolved, fixture.home.join("b"));
    }

    #[test]
    fn a_path_outside_every_root_is_out_of_scope_even_if_missing() {
        let fixture = fixture();

        assert_eq!(fixture.scope.resolve(text(&fixture.outside.join("nope"))), Err(ScopeError::OutOfScope));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_pointing_outside_the_root_is_out_of_scope() {
        let fixture = fixture();
        std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&fixture.outside, fixture.home.join("link")).unwrap();
        std::os::unix::fs::symlink(fixture.outside.join("secret.txt"), fixture.home.join("file-link")).unwrap();

        assert_eq!(
            fixture.scope.resolve(&format!("{}/link/secret.txt", text(&fixture.home))),
            Err(ScopeError::OutOfScope)
        );
        assert_eq!(fixture.scope.resolve(text(&fixture.home.join("file-link"))), Err(ScopeError::OutOfScope));
        // 連結本身不存在的新檔案也一樣(經由指向外面的資料夾建立)。
        assert_eq!(
            fixture.scope.resolve(&format!("{}/link/new.txt", text(&fixture.home))),
            Err(ScopeError::OutOfScope)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_inside_the_root_is_followed_and_loops_are_not_found() {
        let fixture = fixture();
        std::fs::create_dir(fixture.home.join("real")).unwrap();
        std::os::unix::fs::symlink(fixture.home.join("real"), fixture.home.join("alias")).unwrap();
        std::os::unix::fs::symlink(fixture.home.join("loop-b"), fixture.home.join("loop-a")).unwrap();
        std::os::unix::fs::symlink(fixture.home.join("loop-a"), fixture.home.join("loop-b")).unwrap();

        assert_eq!(
            fixture.scope.resolve_existing(text(&fixture.home.join("alias"))).unwrap().resolved,
            fixture.home.join("real")
        );
        assert_eq!(fixture.scope.resolve(text(&fixture.home.join("loop-a"))), Err(ScopeError::NotFound));
    }

    #[test]
    fn excluded_and_missing_look_the_same() {
        let fixture = fixture();
        std::fs::create_dir(fixture.home.join(".ssh")).unwrap();
        std::fs::write(fixture.home.join(".ssh").join("id_ed25519"), "key").unwrap();
        std::fs::write(fixture.home.join(".env"), "TOKEN=1").unwrap();

        let excluded_directory = fixture.scope.resolve_existing(text(&fixture.home.join(".ssh").join("id_ed25519")));
        let excluded_file = fixture.scope.resolve_existing(text(&fixture.home.join(".env")));
        let missing = fixture.scope.resolve_existing(text(&fixture.home.join("missing")));

        assert_eq!(excluded_directory, Err(ScopeError::NotFound));
        assert_eq!(excluded_file, missing);
        assert_eq!(missing, Err(ScopeError::NotFound));
        // 排除項目連新增也不行(不能在排除位置建立東西)。
        assert_eq!(fixture.scope.resolve(text(&fixture.home.join(".ssh").join("new"))), Err(ScopeError::NotFound));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_an_excluded_target_is_not_found() {
        let fixture = fixture();
        std::fs::create_dir(fixture.home.join(".ssh")).unwrap();
        std::fs::write(fixture.home.join(".ssh").join("config"), "x").unwrap();
        std::os::unix::fs::symlink(fixture.home.join(".ssh"), fixture.home.join("innocent")).unwrap();

        assert_eq!(
            fixture.scope.resolve(&format!("{}/innocent/config", text(&fixture.home))),
            Err(ScopeError::NotFound)
        );
    }

    #[test]
    fn the_state_directory_is_never_reachable_even_when_inside_a_root() {
        let temporary = tempfile::tempdir().unwrap();
        let home = host_files::resolve(temporary.path()).unwrap();
        let state = home.join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(state.join("devices.json"), "{}").unwrap();
        let scope = FileScope::new(vec![home.clone()], &state);

        assert_eq!(scope.resolve_existing(text(&state.join("devices.json"))), Err(ScopeError::NotFound));
        assert_eq!(scope.visible_child(&home, "state"), None);
    }

    #[test]
    fn a_new_path_resolves_with_its_missing_tail() {
        let fixture = fixture();

        let scoped = fixture.scope.resolve(&format!("{}/a/b/new.txt", text(&fixture.home))).unwrap();

        assert_eq!(scoped.resolved, fixture.home.join("a").join("b").join("new.txt"));
        assert!(!scoped.exists);
        assert_eq!(fixture.scope.resolve_existing(text(&scoped.resolved)), Err(ScopeError::NotFound));
    }

    #[test]
    fn a_root_is_recognised_as_a_root() {
        let fixture = fixture();
        std::fs::create_dir(fixture.home.join("sub")).unwrap();

        assert!(fixture.scope.is_root(&fixture.home));
        assert!(!fixture.scope.is_root(&fixture.home.join("sub")));
    }

    #[test]
    fn opening_a_file_rechecks_the_handle() {
        let fixture = fixture();
        let file = fixture.home.join("notes.md");
        std::fs::write(&file, "hello").unwrap();
        let scoped = fixture.scope.resolve_existing(text(&file)).unwrap();

        assert!(fixture.scope.open_file(&scoped).is_ok());

        // 檢查之後檔案被換成範圍外的位置:handle 核對擋下。
        let outside_file = fixture.outside.join("secret.txt");
        std::fs::write(&outside_file, "secret").unwrap();
        let handle = File::open(&outside_file).unwrap();
        assert_eq!(fixture.scope.verify_handle(&handle), Err(ScopeError::OutOfScope));
        let forged = ScopedPath {
            resolved: outside_file,
            exists: true,
        };
        assert_eq!(fixture.scope.open_file(&forged).err(), Some(ScopeError::OutOfScope));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_symlink_after_resolving_is_refused_on_open() {
        let fixture = fixture();
        let file = fixture.home.join("notes.md");
        std::fs::write(&file, "hello").unwrap();
        std::fs::write(fixture.outside.join("secret.txt"), "secret").unwrap();
        let scoped = fixture.scope.resolve_existing(text(&file)).unwrap();

        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(fixture.outside.join("secret.txt"), &file).unwrap();

        assert_eq!(fixture.scope.open_file(&scoped).err(), Some(ScopeError::OutOfScope));
    }

    #[cfg(unix)]
    #[test]
    fn listing_hides_excluded_and_outside_children() {
        let fixture = fixture();
        std::fs::write(fixture.home.join("visible.txt"), "x").unwrap();
        std::fs::write(fixture.home.join(".env"), "x").unwrap();
        std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(fixture.outside.join("secret.txt"), fixture.home.join("escape")).unwrap();
        std::os::unix::fs::symlink(fixture.home.join("nowhere"), fixture.home.join("dangling")).unwrap();

        assert_eq!(
            fixture.scope.visible_child(&fixture.home, "visible.txt"),
            Some(fixture.home.join("visible.txt"))
        );
        assert_eq!(fixture.scope.visible_child(&fixture.home, ".env"), None);
        assert_eq!(fixture.scope.visible_child(&fixture.home, "escape"), None);
        assert_eq!(fixture.scope.visible_child(&fixture.home, "dangling"), None);
    }

    #[test]
    fn no_roots_means_nothing_is_in_scope() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = FileScope::new(Vec::new(), &temporary.path().join("state"));

        assert_eq!(scope.resolve(text(temporary.path())), Err(ScopeError::OutOfScope));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_compare_case_insensitively_and_accept_both_separators() {
        let fixture = fixture();
        std::fs::write(fixture.home.join("Notes.md"), "x").unwrap();
        let upper = text(&fixture.home.join("NOTES.MD")).to_uppercase().replace('\\', "/");

        assert!(fixture.scope.resolve_existing(&upper).is_ok());
        assert_eq!(
            fixture.scope.resolve(&format!("{}\\..\\..\\outside", text(&fixture.home))),
            Err(ScopeError::OutOfScope)
        );
    }

    /// `mklink /J 連結 目標`(junction 不需要系統管理員權限)。命令列以 `raw_arg` 組:`cmd /C` 的跳脫規則與 Rust 預設的不同,路徑可能有空白。
    #[cfg(windows)]
    fn make_junction(link: &Path, target: &Path) {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(format!("mklink /J \"{}\" \"{}\"", link.display(), target.display()))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J 失敗");
    }

    /// 8.3 短名(`cmd` 的 `%~sI`);磁碟區沒開 8.3 時原樣回傳長名,測試仍成立但沒有驗到短名。
    #[cfg(windows)]
    fn short_name(path: &Path) -> String {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(format!("for %I in (\"{}\") do @echo %~sI", path.display()))
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_pointing_outside_the_root_is_out_of_scope_and_one_inside_is_followed() {
        let fixture = fixture();
        std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();
        make_junction(&fixture.home.join("escape"), &fixture.outside);
        std::fs::create_dir(fixture.home.join("real")).unwrap();
        make_junction(&fixture.home.join("alias"), &fixture.home.join("real"));

        assert_eq!(
            fixture.scope.resolve(&format!("{}\\escape\\secret.txt", text(&fixture.home))),
            Err(ScopeError::OutOfScope)
        );
        assert_eq!(
            fixture.scope.resolve(&format!("{}\\escape\\new.txt", text(&fixture.home))),
            Err(ScopeError::OutOfScope)
        );
        assert_eq!(fixture.scope.visible_child(&fixture.home, "escape"), None);
        assert_eq!(
            fixture.scope.resolve_existing(text(&fixture.home.join("alias"))).unwrap().resolved,
            fixture.home.join("real")
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_root_normalizes_and_works_as_a_root() {
        assert_eq!(normalize("C:\\"), Some(PathBuf::from("C:\\")));
        assert_eq!(normalize("c:/a/../.."), Some(PathBuf::from("c:\\")));
        assert_eq!(normalize("C:/Users/demo/../x"), Some(PathBuf::from("C:\\Users\\x")));

        // 磁碟機根目錄當允許的根目錄:底下的暫存檔在範圍內,根目錄本身是根目錄。
        let temporary = tempfile::tempdir().unwrap();
        let real = host_files::resolve(temporary.path()).unwrap();
        let drive_root = PathBuf::from(format!("{}\\", &text(&real)[..2]));
        let scope = FileScope::new(vec![drive_root.clone()], &real.join("state"));
        std::fs::write(real.join("f.txt"), "x").unwrap();

        assert!(scope.is_root(&drive_root));
        assert!(scope.resolve_existing(text(&real.join("f.txt"))).is_ok());
        assert_eq!(
            scope.resolve(&format!("{}\\..\\..\\..\\..", text(&real))).map(|scoped| scoped.resolved),
            Ok(drive_root)
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_root_is_matched_regardless_of_drive_letter_and_folder_case() {
        let fixture = fixture();
        std::fs::write(fixture.home.join("Notes.md"), "x").unwrap();
        let lower = text(&fixture.home.join("Notes.md")).to_lowercase();

        let scoped = fixture.scope.resolve_existing(&lower).unwrap();

        assert!(fixture.scope.is_root(Path::new(&text(&fixture.home).to_uppercase())));
        assert!(host_files::is_under_or_same(&scoped.resolved, &fixture.home));
    }

    #[cfg(windows)]
    #[test]
    fn an_8_3_short_name_cannot_reach_outside_the_root_and_resolves_to_the_long_name_inside() {
        let fixture = fixture();
        let long_inside = fixture.home.join("Long Inside Folder");
        let long_outside = fixture.outside.join("Long Outside Folder");
        std::fs::create_dir(&long_inside).unwrap();
        std::fs::create_dir(&long_outside).unwrap();
        std::fs::write(long_inside.join("a.txt"), "x").unwrap();
        std::fs::write(long_outside.join("b.txt"), "x").unwrap();

        let short_inside = short_name(&long_inside);
        let short_outside = short_name(&long_outside);

        assert_eq!(
            fixture.scope.resolve_existing(&format!("{short_inside}\\a.txt")).unwrap().resolved,
            long_inside.join("a.txt")
        );
        assert_eq!(fixture.scope.resolve_existing(&format!("{short_outside}\\b.txt")), Err(ScopeError::OutOfScope));
    }
}

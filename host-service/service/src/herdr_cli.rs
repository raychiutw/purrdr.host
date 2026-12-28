//! herdr CLI:Pane 終端機以子行程執行 `herdr terminal session control`(ADR-0010 唯一會執行的 herdr CLI)。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::herdr_socket::Platform;
use crate::installed_version::InstalledVersions;

/// 查找位置上的 herdr 檔案。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    pub files: Vec<PathBuf>,
    /// 叫 herdr 但沒有執行權限的檔案:不能執行,也不能當成「確定沒裝」。
    pub unrunnable: Vec<PathBuf>,
    /// 有查不了的位置(沒有權限、不知道家目錄):沒有檔案不代表沒裝。
    pub unknown: bool,
}

impl Candidates {
    /// 可執行的一般檔案才算(Unix 看執行位元)。
    fn add(&mut self, candidate: PathBuf) {
        match std::fs::metadata(&candidate) {
            Ok(metadata) if metadata.is_file() && is_executable(&metadata) => self.files.push(candidate),
            Ok(metadata) if metadata.is_file() => self.unrunnable.push(candidate),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {}
            Err(_) => self.unknown = true,
        }
    }
}

fn is_executable(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

/// 找 herdr 執行檔的位置。
#[derive(Debug, Clone, Default)]
pub struct HerdrSearch {
    /// `PATH`。
    pub path: Option<String>,
    /// `HOME`。
    pub home: Option<String>,
    /// `LOCALAPPDATA`(Windows)。
    pub local_app_data: Option<String>,
}

impl HerdrSearch {
    /// 目前行程的環境;Unix 另外找 Homebrew 與 `/usr/local/bin`(自動啟動時 PATH 只有系統目錄)。
    pub fn from_process(platform: Platform) -> Self {
        let variable = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let mut path = variable("PATH");
        if platform == Platform::Unix {
            path = Some([path.as_deref().unwrap_or_default(), "/opt/homebrew/bin", "/usr/local/bin"].join(":"));
        }
        HerdrSearch {
            path,
            home: variable("HOME"),
            local_app_data: variable("LOCALAPPDATA"),
        }
    }

    /// 依序找 PATH、herdr 的安裝位置(Unix `~/.local/bin`、`~/bin`;Windows `%LOCALAPPDATA%\Programs\Herdr\bin`),
    /// 回第一個可執行的檔案。
    pub fn locate(&self, platform: Platform) -> Option<PathBuf> {
        self.candidates(platform).files.into_iter().next()
    }

    /// 查找位置上所有可執行的檔案。
    pub fn candidates(&self, platform: Platform) -> Candidates {
        let (separator, name) = match platform {
            Platform::Unix => (':', "herdr"),
            Platform::Windows => (';', "herdr.exe"),
        };
        let path_directories = self
            .path
            .iter()
            .flat_map(|path| path.split(separator))
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from);
        let install_directories: Vec<PathBuf> = match platform {
            Platform::Unix => self
                .home
                .iter()
                .flat_map(|home| [Path::new(home).join(".local").join("bin"), Path::new(home).join("bin")])
                .collect(),
            Platform::Windows => self
                .local_app_data
                .iter()
                .map(|local| Path::new(local).join("Programs").join("Herdr").join("bin"))
                .collect(),
        };
        // 不知道家目錄就看不到安裝位置,找不到不代表沒裝。
        let unknown = match platform {
            Platform::Unix => self.home.is_none(),
            Platform::Windows => self.local_app_data.is_none(),
        };
        let mut found = Candidates {
            unknown,
            ..Candidates::default()
        };
        for candidate in path_directories.chain(install_directories).map(|directory| directory.join(name)) {
            found.add(candidate);
        }
        found
    }
}

/// 檔案識別:沒變就不必再問一次 `--version`。
///
/// 看不出來的變化(記住的「能執行」會沿用到主機服務重啟):shell 包裝檔指向的程式或直譯器被換掉、
/// 掛載改成 `noexec`、系統政策改變;Windows 只有大小與修改時間(沒有 inode、ctime)。
/// 這些情況啟動伺服器時會以 `start_failed` 失敗,不會因此多裝一份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    size: u64,
    modified: Option<SystemTime>,
    inode: (u64, u64),
    /// Unix 的 ctime:只改權限、擁有者、擴充屬性時大小與修改時間不變。
    changed: (i64, i64),
}

impl FileIdentity {
    /// 跟著符號連結看到實際執行的檔案;讀不到時回 None(不記、也不沿用)。
    pub(crate) fn of(path: &Path) -> Option<FileIdentity> {
        let metadata = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let (inode, changed) = {
            use std::os::unix::fs::MetadataExt;
            ((metadata.dev(), metadata.ino()), (metadata.ctime(), metadata.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let (inode, changed) = ((0, 0), (0, 0));
        Some(FileIdentity {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            inode,
            changed,
        })
    }
}

/// `--version` 的期限與成功過的檔案(所有 [`HerdrCli`] 複本共用)。失敗與逾時不記。
#[derive(Debug)]
pub(crate) struct Probes {
    pub(crate) timeout: Duration,
    ran: Mutex<HashMap<PathBuf, FileIdentity>>,
}

impl Probes {
    fn new(timeout: Duration) -> Arc<Probes> {
        Arc::new(Probes {
            timeout,
            ran: Mutex::default(),
        })
    }

    pub(crate) fn ran(&self, program: &Path, identity: FileIdentity) -> bool {
        self.ran.lock().unwrap().get(program) == Some(&identity)
    }

    pub(crate) fn record(&self, program: &Path, identity: FileIdentity) {
        self.ran.lock().unwrap().insert(program.to_owned(), identity);
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 代為安裝裝到一半的記號與它要裝的位置:記號還在時,那個位置上壞掉的 herdr 是我們的,可以重裝。
#[derive(Debug, Clone)]
pub struct InterruptedInstall {
    pub marker: PathBuf,
    pub target: PathBuf,
}

/// 執行 herdr CLI 的方式。
#[derive(Debug, Clone)]
pub struct HerdrCli {
    /// `None`:每次執行時才找(herdr 可能在主機服務啟動後才安裝)。
    program: Option<PathBuf>,
    /// 執行檔後面固定的參數(測試的假 herdr CLI)。
    program_arguments: Vec<String>,
    session: Option<String>,
    /// 查找位置;None 依主機服務的環境。
    search: Option<HerdrSearch>,
    probes: Arc<Probes>,
    versions: InstalledVersions,
    /// 子程序的家目錄;只有測試換掉。
    home: Option<PathBuf>,
    interrupted_install: Option<InterruptedInstall>,
}

impl HerdrCli {
    /// 每次執行時才找 herdr;`session` 以 `--session` 放在子指令前。
    pub fn search(session: Option<&str>) -> Self {
        HerdrCli {
            program: None,
            program_arguments: Vec::new(),
            session: session.filter(|name| !name.is_empty()).map(str::to_owned),
            search: None,
            probes: Probes::new(PROBE_TIMEOUT),
            versions: InstalledVersions::default(),
            home: None,
            interrupted_install: None,
        }
    }

    /// 同 [`HerdrCli::search`],查找位置用指定的(測試:不看這台電腦的 herdr)。
    pub fn searching(search: HerdrSearch) -> Self {
        HerdrCli {
            program: None,
            program_arguments: Vec::new(),
            session: None,
            search: Some(search),
            probes: Probes::new(PROBE_TIMEOUT),
            versions: InstalledVersions::default(),
            home: None,
            interrupted_install: None,
        }
    }

    /// 固定的執行檔與它後面的參數(測試的假 herdr CLI)。
    pub fn at_path(program: PathBuf, program_arguments: Vec<String>) -> Self {
        HerdrCli {
            program: Some(program),
            program_arguments,
            session: None,
            search: None,
            probes: Probes::new(PROBE_TIMEOUT),
            versions: InstalledVersions::default(),
            home: None,
            interrupted_install: None,
        }
    }

    /// `--version` 的期限(測試縮短)。
    pub fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probes = Probes::new(timeout);
        self
    }

    pub fn with_home(mut self, home: Option<PathBuf>) -> Self {
        self.home = home;
        self
    }

    pub(crate) fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn with_interrupted_install(mut self, interrupted_install: Option<InterruptedInstall>) -> Self {
        self.interrupted_install = interrupted_install;
        self
    }

    pub(crate) fn versions(&self) -> &InstalledVersions {
        &self.versions
    }

    pub(crate) fn probes(&self) -> &Probes {
        &self.probes
    }

    /// `program` 是不是我們裝到一半的那個;回傳記號。
    pub(crate) fn interrupted_marker(&self, program: &Path) -> Option<&Path> {
        let install = self.interrupted_install.as_ref().filter(|install| install.marker.is_file())?;
        // PATH 上的寫法可能是另一種大小寫或經過 junction。
        let same = program == install.target || matches!((std::fs::canonicalize(program), std::fs::canonicalize(&install.target)), (Ok(a), Ok(b)) if a == b);
        same.then_some(install.marker.as_path())
    }

    /// 指定 herdr session(`--session`)。
    pub fn with_session(mut self, session: &str) -> Self {
        self.session = Some(session.to_owned()).filter(|name| !name.is_empty());
        self
    }

    /// 經執行中的 herdr 伺服器的子指令前的參數(含 `--session`)。
    pub fn leading_arguments(&self) -> Vec<String> {
        let session = self.session.iter().flat_map(|name| ["--session".to_owned(), name.clone()]);
        self.program_arguments.iter().cloned().chain(session).collect()
    }

    /// 不分 session 的子指令(例如 plugin install,對所有 session 生效)前的參數。
    pub fn program_arguments(&self) -> &[String] {
        &self.program_arguments
    }

    /// 要嘗試的執行檔。
    pub fn candidates(&self) -> Candidates {
        match &self.program {
            Some(program) => {
                let mut found = Candidates::default();
                found.add(program.clone());
                found
            }
            None => {
                let platform = Platform::current();
                self.search.clone().unwrap_or_else(|| HerdrSearch::from_process(platform)).candidates(platform)
            }
        }
    }

    /// 要執行的檔案;找不到時回 `herdr`,由執行失敗回報。
    pub(crate) fn program(&self) -> PathBuf {
        self.program
            .clone()
            .unwrap_or_else(|| self.candidates().files.into_iter().next().unwrap_or_else(|| PathBuf::from("herdr")))
    }
}

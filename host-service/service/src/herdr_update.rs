//! 查 herdr 有沒有新版,並執行 herdr 自己的更新(ADR-0040)。
//!
//! 只執行固定的 `herdr update`,stdin 不是終端機:herdr 換掉自己的執行檔,正在執行的伺服器與裡面的 Agent 照常;
//! 要先結束伺服器才能更新的,它不會更新。由套件管理工具安裝的不執行,回可以拷貝的指令。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::herdr_cli::HerdrCli;
use crate::herdr_client::HerdrClient;
use crate::herdr_setup::{self, FetchError, HerdrSetupOptions, Located, NESTED_VARIABLES, SetupLock, locate_runnable};
use crate::protocol::{HerdrSetupFailure, HerdrUpdateCheckResult, HerdrUpdateFailure, HerdrUpdateMethod, HerdrUpdatePhase};
use crate::shutdown::{ProcessTable, SystemProcesses, same_process};
use crate::update::Version;

const HERDR_RELEASES_URL: &str = "https://herdr.dev/latest.json";
const HOMEBREW_FORMULA_URL: &str = "https://formulae.brew.sh/api/formula/herdr.json";
const RELEASES_TIMEOUT: Duration = Duration::from_secs(20);
const MAXIMUM_RELEASES_BYTES: u64 = 4 << 20;
/// 更新要看這台主機上所有的 herdr,不只主機服務用的那一個。
const SESSION_VARIABLES: [&str; 2] = ["HERDR_SESSION", "HERDR_SOCKET_PATH"];
/// 更新時的工作資料夾在 `~/.purrdr` 底下的名稱;要先拿到安裝鎖才能用。
const WORKSPACE: &str = "herdr-update";
/// 工作資料夾裡記著 herdr 裝在哪個資料夾的檔案。
const INSTALLED_IN: &str = "installed-in";
/// 工作資料夾裡記著正在更新的 herdr 是哪個程序、什麼時候啟動的檔案。
const UPDATER: &str = "updater";
const MISE_INSTALLS: &str = "MISE_INSTALLS_DIR";
const BY_HAND: &str = "herdr update";

/// 哪一份版本清單。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseList {
    Herdr,
    Homebrew,
}

/// 取得版本清單。正式是 [`OfficialReleases`](固定網址),測試換成假的。
pub trait HerdrReleases: Send + Sync + std::fmt::Debug {
    /// 阻塞呼叫。
    fn fetch(&self, list: ReleaseList) -> Result<Vec<u8>, FetchError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OfficialReleases;

impl HerdrReleases for OfficialReleases {
    fn fetch(&self, list: ReleaseList) -> Result<Vec<u8>, FetchError> {
        let url = match list {
            ReleaseList::Herdr => HERDR_RELEASES_URL,
            ReleaseList::Homebrew => HOMEBREW_FORMULA_URL,
        };
        herdr_setup::download(url, RELEASES_TIMEOUT, MAXIMUM_RELEASES_BYTES)
    }
}

/// 替使用者安裝 herdr 的套件管理工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackageManager {
    Homebrew,
    Mise,
    Nix,
    /// 每個版本一個資料夾,但看不出是哪一種(例如 mise 改過安裝位置)。
    Unrecognized,
}

impl PackageManager {
    /// 和 herdr 自己的判斷相同:看執行檔(與它指向的檔案)在哪裡。
    fn of(program: &Path) -> Option<PackageManager> {
        let actual = std::fs::canonicalize(program).ok();
        let mise = std::env::var_os(MISE_INSTALLS).filter(|folder| !folder.is_empty()).map(PathBuf::from);
        let at = |path| PackageManager::at(path, mise.as_deref());
        [Some(program), actual.as_deref()].into_iter().flatten().find_map(at)
    }

    fn at(path: &Path, mise_installs: Option<&Path>) -> Option<PackageManager> {
        if path.starts_with("/nix/store") {
            return Some(PackageManager::Nix);
        }
        let mut above = path.iter().rev().map(|part| part.to_string_lossy());
        let (name, bin, version, tool, kept_in) = (above.next()?, above.next()?, above.next()?, above.next()?, above.next()?);
        if (&*name, &*bin, &*tool) != ("herdr", "bin", "herdr") {
            return None;
        }
        if mise_installs.is_some() && path.ancestors().nth(4) == mise_installs {
            return Some(PackageManager::Mise);
        }
        match &*kept_in {
            "Cellar" => Some(PackageManager::Homebrew),
            "installs" => Some(PackageManager::Mise),
            _ => version.parse::<Version>().is_ok().then_some(PackageManager::Unrecognized),
        }
    }

    /// `herdr update` 說不能自己更新時,它提到的那一種。
    fn named_in(output: &str) -> Option<PackageManager> {
        let named = [
            ("Homebrew", PackageManager::Homebrew),
            ("mise", PackageManager::Mise),
            ("Nix", PackageManager::Nix),
        ];
        named.into_iter().find(|(name, _)| output.contains(name)).map(|(_, manager)| manager)
    }

    fn method(self) -> HerdrUpdateMethod {
        match self {
            PackageManager::Homebrew => HerdrUpdateMethod::Homebrew,
            PackageManager::Mise => HerdrUpdateMethod::Mise,
            PackageManager::Nix => HerdrUpdateMethod::Nix,
            PackageManager::Unrecognized => HerdrUpdateMethod::Unknown,
        }
    }

    fn command(self) -> Option<&'static str> {
        match self {
            PackageManager::Homebrew => Some("brew update && brew upgrade herdr"),
            PackageManager::Mise => Some("mise upgrade herdr"),
            PackageManager::Nix => Some("nix profile upgrade herdr"),
            PackageManager::Unrecognized => None,
        }
    }
}

/// 和 herdr 相同:macOS 看執行檔所在的資料夾,Linux 看它指向的檔案所在的;寫不進去就不能更新。
#[cfg(unix)]
fn may_replace(program: &Path) -> bool {
    use rustix::fs::{Access, access};
    folder_of(program).is_none_or(|folder| access(&folder, Access::WRITE_OK | Access::EXEC_OK).is_ok())
}

/// herdr 換執行檔的那個資料夾。
fn folder_of(program: &Path) -> Option<PathBuf> {
    let actual = if cfg!(target_os = "linux") {
        std::fs::canonicalize(program).ok()
    } else {
        None
    };
    actual.as_deref().unwrap_or(program).parent().map(Path::to_owned)
}

/// Windows 的權限要真的寫過才知道,由 herdr 自己說。
#[cfg(not(unix))]
fn may_replace(_: &Path) -> bool {
    true
}

/// 以管理員身分更新的指令。寫完整路徑,`sudo` 的 `PATH` 不一定找得到。
fn as_administrator(program: &Path) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    quoted(program).map(|program| format!("sudo {program} update"))
}

/// 同一個指令,家目錄寫成 `~`。
fn as_administrator_without_home(program: &Path, home: &Path) -> Option<String> {
    let homes = [Some(home.to_owned()), std::fs::canonicalize(home).ok()];
    let inside = homes.iter().flatten().find_map(|home| program.strip_prefix(home).ok());
    match inside {
        Some(inside) => quoted(inside).map(|inside| format!("sudo ~/{inside} update")),
        None => as_administrator(program),
    }
}

/// 可以貼進 shell 的路徑;含控制字元時沒有。
fn quoted(program: &Path) -> Option<String> {
    let program = program.to_str()?;
    let is_plain = program.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/._-+".contains(&byte));
    let quoted = if is_plain {
        program.to_owned()
    } else {
        format!("'{}'", program.replace('\'', r"'\''"))
    };
    (!program.contains(char::is_control)).then_some(quoted)
}

/// 版本清單裡用得到的。
#[derive(Debug, PartialEq, Eq)]
struct Latest {
    version: Version,
    speaks: Speaks,
}

/// herdr 的執行檔與伺服器兩邊都相同才接得上;說不出來的當成接不上。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Speaks {
    /// 不同時 `herdr update` 要先結束伺服器。
    generation: Option<u64>,
    /// 不同時 `herdr update` 照樣換掉執行檔,之後的 Pane 終端機都打不開。
    protocol: Option<u64>,
}

impl Speaks {
    fn is_understood_by(self, other: Speaks) -> bool {
        self.generation.is_some() && self.protocol.is_some() && self == other
    }
}

fn latest_in(list: ReleaseList, content: &[u8]) -> Option<Latest> {
    let content: Value = serde_json::from_slice(content).ok()?;
    let version = match list {
        ReleaseList::Herdr => &content["version"],
        ReleaseList::Homebrew => &content["versions"]["stable"],
    };
    Some(Latest {
        version: version.as_str()?.trim_start_matches('v').parse().ok()?,
        speaks: Speaks {
            generation: content["endpoint_generation"].as_u64(),
            protocol: content["protocol"].as_u64(),
        },
    })
}

/// herdr 的版本與怎麼更新。
#[derive(Debug)]
pub(crate) struct Check {
    pub installed: Option<String>,
    pub running: Option<String>,
    pub latest: Result<String, String>,
    pub available: Option<bool>,
    pub method: HerdrUpdateMethod,
    pub command: Option<String>,
    /// 同一個指令,不帶家目錄的路徑。
    pub command_without_home: Option<String>,
}

impl Check {
    /// 唯讀裝置拿到的指令不帶家目錄的路徑。
    pub(crate) fn answer(self, request_id: String, is_read_only: bool) -> HerdrUpdateCheckResult {
        let (latest_version, latest_error) = match self.latest {
            Ok(version) => (Some(version), None),
            Err(error) => (None, Some(error)),
        };
        HerdrUpdateCheckResult {
            request_id,
            installed_version: self.installed,
            running_version: self.running,
            latest_version,
            latest_error,
            update_available: self.available,
            method: self.method,
            command: if is_read_only { self.command_without_home } else { self.command },
        }
    }
}

/// 目前(或最後一次)更新的進度。
#[derive(Debug, Clone, Default)]
pub(crate) struct Progress {
    pub phase: Phase,
    pub from: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) enum Phase {
    #[default]
    Idle,
    Updating,
    Done {
        to: Option<String>,
    },
    Failed {
        failure: Failure,
        at: Instant,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Failure {
    pub why: HerdrUpdateFailure,
    pub detail: String,
    /// 使用者自己在主機的終端機更新的指令。
    pub command: Option<String>,
}

impl Failure {
    fn new(why: HerdrUpdateFailure, detail: impl Into<String>) -> Self {
        Failure {
            why,
            detail: detail.into(),
            command: None,
        }
    }

    fn with_command(self, command: Option<String>) -> Self {
        Failure { command, ..self }
    }
}

/// 協定說的進度。
#[derive(Debug)]
pub(crate) struct Reported {
    pub phase: HerdrUpdatePhase,
    pub from_version: Option<String>,
    pub to_version: Option<String>,
    pub failure: Option<HerdrUpdateFailure>,
    pub detail: Option<String>,
    pub command: Option<String>,
}

impl Progress {
    pub(crate) fn reported(self) -> Reported {
        let at = |phase| Reported {
            phase,
            from_version: self.from,
            to_version: None,
            failure: None,
            detail: None,
            command: None,
        };
        match self.phase {
            Phase::Idle => at(HerdrUpdatePhase::Idle),
            Phase::Updating => at(HerdrUpdatePhase::Updating),
            Phase::Done { to } => Reported {
                to_version: to,
                ..at(HerdrUpdatePhase::Done)
            },
            Phase::Failed { failure, .. } => Reported {
                failure: Some(failure.why),
                detail: Some(failure.detail),
                command: failure.command,
                ..at(HerdrUpdatePhase::Failed)
            },
        }
    }
}

/// 代為更新 herdr。同一時間只跑一個,和安裝與啟動共用一個鎖;工作不掛在任何一條連線上。
#[derive(Debug, Clone)]
pub struct HerdrUpdate {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    herdr: HerdrClient,
    cli: HerdrCli,
    options: HerdrSetupOptions,
    progress: Mutex<Progress>,
    /// 判斷狀態到記下「進行中」之間只讓一個要求通過。
    beginning: tokio::sync::Mutex<()>,
}

impl HerdrUpdate {
    /// 上一個主機服務在更新途中被結束的話,先清掉留下的暫存檔。
    pub fn new(herdr: HerdrClient, cli: HerdrCli, options: HerdrSetupOptions) -> Self {
        if let Some(home) = herdr_setup::setup_home(&options)
            && Workspace::path(&home).is_dir()
            && let Ok(Some(_lock)) = SetupLock::try_acquire(&home)
        {
            Workspace::clear(&home);
        }
        HerdrUpdate {
            shared: Arc::new(Shared {
                herdr,
                cli,
                options,
                progress: Mutex::default(),
                beginning: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub(crate) fn progress(&self) -> Progress {
        self.shared.progress.lock().unwrap().clone()
    }

    pub(crate) async fn check(&self) -> Check {
        let shared = &self.shared;
        let program = match locate_runnable(&shared.cli).await {
            Located::Found(program) => Some(program),
            Located::Missing => {
                return Check {
                    method: HerdrUpdateMethod::NotInstalled,
                    ..shared.look(None).await
                };
            }
            Located::Unknown(_) => None,
        };
        shared.look(program.as_deref()).await
    }

    /// 開始更新;已在進行中就回它的進度,剛失敗過回上次的結果。還沒開始就做不到的只回給這次要求,不記下來。
    pub(crate) async fn begin(&self) -> Progress {
        let shared = &self.shared;
        let _beginning = shared.beginning.lock().await;
        let current = self.progress();
        match current.phase {
            Phase::Updating => return current,
            Phase::Failed { at, .. } if (shared.options.clock.0)().saturating_duration_since(at) < shared.options.retry_interval => return current,
            _ => {}
        }
        let program = match locate_runnable(&shared.cli).await {
            Located::Found(program) => program,
            Located::Missing => return shared.failed(None, Failure::new(HerdrUpdateFailure::NotInstalled, "herdr is not installed")),
            Located::Unknown(detail) => {
                let detail = detail.unwrap_or_else(|| "cannot tell whether herdr is installed".into());
                return shared.failed(None, Failure::new(HerdrUpdateFailure::Other, detail));
            }
        };
        let from = shared.cli.probes().version(&program);
        let lock = match shared.may_update(&program) {
            Ok(lock) => lock,
            Err(failure) => return shared.failed(from, failure),
        };
        let next = shared.set(Progress {
            phase: Phase::Updating,
            from: from.clone(),
        });
        let shared = shared.clone();
        tokio::spawn(async move {
            let outcome = shared.run(&program, from.as_deref(), &lock).await;
            drop(lock);
            let ended = match outcome {
                Ok(to) => Progress {
                    phase: Phase::Done { to },
                    from,
                },
                Err(failure) => shared.failed(from, failure),
            };
            shared.set(ended);
        });
        next
    }
}

impl Shared {
    fn set(&self, progress: Progress) -> Progress {
        *self.progress.lock().unwrap() = progress.clone();
        progress
    }

    fn failed(&self, from: Option<String>, failure: Failure) -> Progress {
        let detail = herdr_setup::sanitize(&failure.detail, herdr_setup::setup_home(&self.options).as_deref());
        Progress {
            phase: Phase::Failed {
                failure: Failure { detail, ..failure },
                at: (self.options.clock.0)(),
            },
            from,
        }
    }

    fn may_update(&self, program: &Path) -> Result<SetupLock, Failure> {
        if let Some(manager) = PackageManager::of(program) {
            let command = manager.command();
            let advice = command.map(|command| format!("; run `{command}`")).unwrap_or_default();
            let detail = format!("{} was installed by a package manager{advice}", program.display());
            return Err(Failure::new(HerdrUpdateFailure::PackageManager, detail).with_command(command.map(str::to_owned)));
        }
        if !may_replace(program) {
            let detail = format!("cannot write to the folder of {}", program.display());
            return Err(Failure::new(HerdrUpdateFailure::Permission, detail).with_command(as_administrator(program)));
        }
        let busy = "herdr is being installed, started or updated on this computer right now";
        let home = herdr_setup::setup_home(&self.options).ok_or_else(|| Failure::new(HerdrUpdateFailure::Other, "cannot find the home directory"))?;
        let lock = SetupLock::try_acquire(&home).map_err(|error| io_failure(&error))?;
        lock.ok_or_else(|| Failure::new(HerdrUpdateFailure::Other, busy))
    }

    /// `program` 是空的時候判斷不出裝在哪裡。
    async fn look(&self, program: Option<&Path>) -> Check {
        let manager = program.and_then(PackageManager::of);
        let list = match manager {
            Some(PackageManager::Homebrew) => ReleaseList::Homebrew,
            _ => ReleaseList::Herdr,
        };
        let releases = self.options.releases.clone();
        let fetching = tokio::task::spawn_blocking(move || releases.fetch(list));
        let (fetched, running) = tokio::join!(fetching, self.herdr.request("ping", json!({})));
        let latest = match fetched {
            Ok(Ok(content)) => latest_in(list, &content).ok_or_else(|| "the version list cannot be read".to_owned()),
            Ok(Err(FetchError::Network(detail) | FetchError::Incomplete(detail))) => Err(detail),
            Err(error) => Err(error.to_string()),
        };
        let installed = program.and_then(|program| self.cli.probes().version(program));
        let current: Option<Version> = installed.as_deref().and_then(|version| version.parse().ok());
        let available = latest.as_ref().ok().zip(current).map(|(latest, current)| latest.version > current);
        let must_stop = available != Some(false)
            && latest.as_ref().ok().zip(running.as_ref().ok()).is_some_and(|(latest, running)| {
                let running = Speaks {
                    generation: running["capabilities"]["endpoint_protocol_generation"].as_u64(),
                    protocol: running["protocol"].as_u64(),
                };
                available.is_none() || !running.is_understood_by(latest.speaks)
            });
        let (method, command) = match (program, manager) {
            (None, _) => (HerdrUpdateMethod::Unknown, None),
            (Some(_), Some(manager)) => (manager.method(), manager.command().map(str::to_owned)),
            (Some(program), None) if must_stop => {
                let by_administrator = if may_replace(program) { None } else { as_administrator(program) };
                (HerdrUpdateMethod::SessionsMustStop, by_administrator.or_else(|| Some(BY_HAND.to_owned())))
            }
            (Some(program), None) if !may_replace(program) => match as_administrator(program) {
                Some(command) => (HerdrUpdateMethod::NeedsPermission, Some(command)),
                None => (HerdrUpdateMethod::Unknown, None),
            },
            (Some(_), None) => (HerdrUpdateMethod::ByPurrdr, None),
        };
        let command_without_home = match (program, herdr_setup::setup_home(&self.options)) {
            (Some(program), Some(home)) if command.is_some() && command == as_administrator(program) => as_administrator_without_home(program, &home),
            _ => command.clone(),
        };
        Check {
            installed,
            running: running.ok().and_then(|running| running["version"].as_str().map(str::to_owned)),
            latest: latest.map(|latest| latest.version.to_string()),
            available,
            method,
            command,
            command_without_home,
        }
    }

    /// 回更新後的版本。逾時的可能其實換好了,也看一次;只看剛更新的那一個,它跑不起來時別的位置上的不算。
    async fn run(&self, program: &Path, from: Option<&str>, lock: &SetupLock) -> Result<Option<String>, Failure> {
        let now = self.look(Some(program)).await;
        if now.method == HerdrUpdateMethod::SessionsMustStop {
            let running = now.running.unwrap_or_else(|| "an unknown version".to_owned());
            let detail = format!("the running herdr ({running}) does not work with the new version; it has to be restarted, which ends the agents in it");
            return Err(Failure::new(HerdrUpdateFailure::SessionsMustStop, detail).with_command(now.command));
        }
        if let (Err(detail), Some(_)) = (&now.latest, &now.running) {
            return Err(Failure::new(HerdrUpdateFailure::Network, detail.clone()));
        }
        let home = herdr_setup::setup_home(&self.options).ok_or_else(|| Failure::new(HerdrUpdateFailure::Other, "cannot find the home directory"))?;
        let directory = Workspace::create(&home, program).map_err(|error| io_failure(&error))?;
        let result = self.run_in(&directory, program, lock).await;
        Workspace::clear(&home);
        let timed_out = match &result {
            Ok(_) => None,
            Err(failure) if failure.why == HerdrUpdateFailure::Timeout => Some(failure.clone()),
            Err(failure) => return Err(failure.clone()),
        };
        let output = result.unwrap_or_else(|failure| failure.detail);
        if !matches!(locate_runnable(&self.cli).await, Located::Found(found) if found == program) {
            return Err(timed_out.unwrap_or_else(|| Failure::new(HerdrUpdateFailure::Other, format!("{output}\nherdr does not run after the update"))));
        }
        let to = self.cli.probes().version(program);
        let has_changed = to.as_deref() != from;
        if let Some(failure) = timed_out {
            return if has_changed && to.is_some() { Ok(to) } else { Err(failure) };
        }
        if has_changed || to.is_none() || output.contains("already up to date") {
            return Ok(to);
        }
        let must_stop = ["must stop", "not updated"].iter().any(|said| output.contains(said));
        Err(if must_stop {
            Failure::new(HerdrUpdateFailure::SessionsMustStop, output).with_command(Some(BY_HAND.to_owned()))
        } else {
            Failure::new(HerdrUpdateFailure::Other, output)
        })
    }

    async fn run_in(&self, directory: &Path, program: &Path, lock: &SetupLock) -> Result<String, Failure> {
        let io = |error: std::io::Error| io_failure(&error);
        let log_path = directory.join("output.log");
        let log = std::fs::File::create(&log_path).map_err(io)?;
        let mut command = std::process::Command::new(program);
        command
            .args(self.cli.program_arguments())
            .arg("update")
            .current_dir(directory)
            .stdin(lock.stdin().map_err(io)?)
            .stdout(log.try_clone().map_err(io)?)
            .stderr(log);
        for name in NESTED_VARIABLES.iter().chain(&SESSION_VARIABLES) {
            command.env_remove(name);
        }
        if cfg!(windows) {
            command.env("TMP", directory).env("TEMP", directory);
        }
        herdr_setup::hide_window(&mut command);
        herdr_setup::isolate(&mut command, self.options.home.as_deref());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = tokio::process::Command::from(command).kill_on_drop(true).spawn().map_err(io)?;
        if let Some(id) = child.id() {
            std::fs::write(directory.join(UPDATER), format!("{id} {}", now_ms())).map_err(io)?;
        }
        match tokio::time::timeout(self.options.install_timeout, child.wait()).await {
            Ok(Ok(status)) => {
                let output = herdr_setup::tail(&log_path);
                if status.success() { Ok(output) } else { Err(failure(program, output)) }
            }
            Ok(Err(error)) => Err(io(error)),
            Err(_) => {
                herdr_setup::kill_tree(&mut child).await;
                let detail = format!("{}\nherdr update timed out", herdr_setup::tail(&log_path));
                Err(Failure::new(HerdrUpdateFailure::Timeout, detail))
            }
        }
    }
}

/// 更新時的工作資料夾。拿著安裝鎖的人才能建立與清掉;Windows 的 herdr 不繼承那個鎖,所以還要看它是不是還在跑。
struct Workspace;

impl Workspace {
    fn path(home: &Path) -> PathBuf {
        home.join(".purrdr").join(WORKSPACE)
    }

    fn create(home: &Path, program: &Path) -> std::io::Result<PathBuf> {
        Workspace::clear(home);
        let directory = Workspace::path(home);
        if directory.exists() {
            return Err(std::io::Error::other("an earlier herdr update is still running"));
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&directory)?;
        if let Some(folder) = folder_of(program).as_deref().and_then(Path::to_str) {
            std::fs::write(directory.join(INSTALLED_IN), folder)?;
        }
        Ok(directory)
    }

    /// 連同 herdr 下載到執行檔旁邊、還沒換上的那一份;還有人在寫的不動。
    fn clear(home: &Path) {
        let directory = Workspace::path(home);
        if Workspace::is_in_use(&directory) {
            return;
        }
        if let Ok(folder) = std::fs::read_to_string(directory.join(INSTALLED_IN)) {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .and_then(writer_of)
                    .is_some_and(|writer| !SystemProcesses.is_alive(writer))
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    fn is_in_use(directory: &Path) -> bool {
        let updater = std::fs::read_to_string(directory.join(UPDATER)).ok();
        let recorded = updater.as_deref().and_then(|text| text.split_once(' '));
        recorded
            .and_then(|(id, started)| Some((id.parse().ok()?, started.parse().ok()?)))
            .is_some_and(|(id, started)| SystemProcesses.is_alive(id) && same_process(started, SystemProcesses.started_at_ms(id)))
    }
}

fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// `.herdr-update-<pid>.tmp` 是哪個程序寫的。
fn writer_of(name: &str) -> Option<u32> {
    name.strip_prefix(".herdr-update-")?.strip_suffix(".tmp")?.parse().ok()
}

fn io_failure(error: &std::io::Error) -> Failure {
    let why = match herdr_setup::io_failure(error) {
        HerdrSetupFailure::Permission => HerdrUpdateFailure::Permission,
        _ => HerdrUpdateFailure::Other,
    };
    Failure::new(why, error.to_string())
}

/// `herdr update` 沒有成功結束。
fn failure(program: &Path, output: String) -> Failure {
    let why = classify(&output);
    let command = match why {
        HerdrUpdateFailure::PackageManager => PackageManager::named_in(&output).and_then(PackageManager::command).map(str::to_owned),
        HerdrUpdateFailure::SessionsMustStop => Some(BY_HAND.to_owned()),
        HerdrUpdateFailure::Permission => as_administrator(program),
        _ => None,
    };
    Failure::new(why, output).with_command(command)
}

/// 依 `herdr update` 的輸出判斷失敗原因。
fn classify(output: &str) -> HerdrUpdateFailure {
    let mentions = |needles: &[&str]| needles.iter().any(|needle| output.contains(needle));
    if mentions(&["self-update is disabled"]) {
        return HerdrUpdateFailure::PackageManager;
    }
    if mentions(&["must stop for this update"]) {
        return HerdrUpdateFailure::SessionsMustStop;
    }
    if mentions(&["install directory not writable"]) {
        return HerdrUpdateFailure::Permission;
    }
    if mentions(&["failed to fetch update manifest"]) {
        return HerdrUpdateFailure::Network;
    }
    match herdr_setup::classify(output) {
        HerdrSetupFailure::Network => HerdrUpdateFailure::Network,
        HerdrSetupFailure::Verification => HerdrUpdateFailure::Verification,
        HerdrSetupFailure::Permission => HerdrUpdateFailure::Permission,
        _ => HerdrUpdateFailure::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_official_addresses_are_used() {
        assert_eq!(HERDR_RELEASES_URL, "https://herdr.dev/latest.json");
        assert_eq!(HOMEBREW_FORMULA_URL, "https://formulae.brew.sh/api/formula/herdr.json");
    }

    #[cfg(unix)]
    #[test]
    fn package_managers_are_recognized_by_where_herdr_is() {
        for (path, manager) in [
            ("/opt/homebrew/Cellar/herdr/0.9.5/bin/herdr", Some(PackageManager::Homebrew)),
            ("/home/linuxbrew/.linuxbrew/Cellar/herdr/0.9.5_1/bin/herdr", Some(PackageManager::Homebrew)),
            ("/Users/demo/.local/share/mise/installs/herdr/0.9.5/bin/herdr", Some(PackageManager::Mise)),
            ("/nix/store/abc-herdr-0.9.5/bin/herdr", Some(PackageManager::Nix)),
            ("/Users/demo/.local/bin/herdr", None),
            ("/Users/demo/Cellar/other/0.9.5/bin/herdr", None),
            ("/data/tools/herdr/0.9.5/bin/herdr", Some(PackageManager::Unrecognized)),
            ("/opt/herdr/current/bin/herdr", None),
            ("/herdr", None),
        ] {
            assert_eq!(PackageManager::at(Path::new(path), None), manager, "{path}");
        }
        let moved = Path::new("/data/tools/herdr/latest/bin/herdr");
        assert_eq!(PackageManager::at(moved, Some(Path::new("/data/tools"))), Some(PackageManager::Mise));
        assert_eq!(PackageManager::at(moved, Some(Path::new("/data"))), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_command_for_an_administrator_can_be_pasted_into_a_shell() {
        let command = |path: &str| as_administrator(Path::new(path));
        assert_eq!(command("/usr/local/bin/herdr").as_deref(), Some("sudo /usr/local/bin/herdr update"));
        assert_eq!(
            command("/opt/my $tools/it's/herdr").as_deref(),
            Some(r"sudo '/opt/my $tools/it'\''s/herdr' update")
        );
        assert_eq!(command("/opt/a\nb/herdr"), None);
        let without_home = |path: &str| as_administrator_without_home(Path::new(path), Path::new("/Users/demo"));
        assert_eq!(without_home("/Users/demo/.local/bin/herdr").as_deref(), Some("sudo ~/.local/bin/herdr update"));
        assert_eq!(without_home("/Users/demo/my tools/herdr").as_deref(), Some("sudo ~/'my tools/herdr' update"));
        assert_eq!(without_home("/usr/local/bin/herdr").as_deref(), Some("sudo /usr/local/bin/herdr update"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_package_manager_counts() {
        let home = tempfile::tempdir().unwrap();
        let kept = home.path().join("Cellar/herdr/0.9.5/bin/herdr");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "").unwrap();
        let link = home.path().join("herdr");
        std::os::unix::fs::symlink(&kept, &link).unwrap();

        assert_eq!(PackageManager::of(&link), Some(PackageManager::Homebrew));
    }

    #[test]
    fn both_version_lists_are_read_and_anything_else_is_not_a_version() {
        let latest = |version: &str, generation, protocol| {
            Some(Latest {
                version: version.parse().unwrap(),
                speaks: Speaks { generation, protocol },
            })
        };
        let herdr = br#"{"version": "0.9.5", "protocol": 22, "endpoint_generation": 1, "assets": {}}"#;
        assert_eq!(latest_in(ReleaseList::Herdr, herdr), latest("0.9.5", Some(1), Some(22)));
        assert_eq!(
            latest_in(ReleaseList::Homebrew, br#"{"name": "herdr", "versions": {"stable": "0.9.4"}}"#),
            latest("0.9.4", None, None)
        );
        for broken in [&b"<html>"[..], b"{}", br#"{"version": "soon"}"#, br#"{"version": 9}"#] {
            assert_eq!(latest_in(ReleaseList::Herdr, broken), None);
        }
    }

    /// 文字取自 herdr 0.9.5 的原始碼(`src/update.rs`)。
    #[test]
    fn what_herdr_says_is_sorted_into_reasons() {
        for (output, why) in [
            (
                "self-update is disabled for Homebrew installs; run `brew update && brew upgrade herdr`",
                HerdrUpdateFailure::PackageManager,
            ),
            (
                "update failed: one or more Herdr sessions must stop for this update. Stop running Herdr sessions when ready",
                HerdrUpdateFailure::SessionsMustStop,
            ),
            (
                "update failed: install directory not writable: /usr/local/bin (Permission denied (os error 13)).",
                HerdrUpdateFailure::Permission,
            ),
            (
                "update failed: failed to replace binary: Permission denied (os error 13)",
                HerdrUpdateFailure::Permission,
            ),
            ("update failed: failed to fetch update manifest", HerdrUpdateFailure::Network),
            ("update failed: download failed", HerdrUpdateFailure::Network),
            (
                "update failed: downloaded update checksum verification failed: mismatch",
                HerdrUpdateFailure::Verification,
            ),
            ("update failed: no binary for linux-riscv64 in update manifest", HerdrUpdateFailure::Other),
            ("", HerdrUpdateFailure::Other),
        ] {
            assert_eq!(classify(output), why, "{output}");
        }
    }
}

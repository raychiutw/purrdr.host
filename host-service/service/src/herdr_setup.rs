//! herdr 能不能用,以及代為安裝與啟動(raychiutw/purrdr.host#432、ADR-0040)。
//!
//! 能不能用只在 [`readiness`] 判斷:socket 有回應就是可用;沒人在聽才找**能執行**的 herdr,找的位置與實際執行時相同。
//! 安裝只執行 herdr 官方固定網址的安裝程式([`OfficialInstaller`]):先下載到自己的暫存檔、確認完整再執行,有期限。
//! Unix 先裝到安裝位置旁的暫存資料夾,驗證能執行才原子地放到正式位置,不覆蓋任何既有檔案;所以安裝程式
//! 被中斷(主機服務停止時可能被結束,也可能留下來跑完)不會留下半套。整台主機同時只有一份([`SetupLock`],
//! 進行中主機服務不更新)。啟動的伺服器要脫離主機服務,不能跟著結束
//! (macOS 另開 process group;Linux 在 systemd 底下放進另一個 unit;Windows 脫離看門狗的 job)。

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::io::AsyncReadExt;

use crate::herdr_cli::{FileIdentity, HerdrCli, InterruptedInstall};
use crate::herdr_client::{HerdrClient, HerdrFailure};
use crate::herdr_socket::Platform;
use crate::herdr_update::{HerdrReleases, OfficialReleases};
use crate::protocol::{HerdrReadiness, HerdrSetupFailure, HerdrSetupPhase};
use crate::version_command::{self, Outcome};

const UNIX_INSTALLER_URL: &str = "https://herdr.dev/install.sh";
const WINDOWS_INSTALLER_URL: &str = "https://herdr.dev/install.ps1";
const MAXIMUM_SCRIPT_BYTES: u64 = 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// 讀原始輸出的結尾這麼多;`detail` 整理後最多 [`DETAIL_CHARACTERS`] 字。
const OUTPUT_TAIL_BYTES: u64 = 4000;
const DETAIL_CHARACTERS: usize = 2000;
/// Unix 安裝用的暫存資料夾前綴(在安裝位置旁);只有這個前綴的會被清掉。
const STAGING_PREFIX: &str = ".purrdr-herdr-staging-";
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// 使用者環境裡會改變安裝程式下載來源或安裝位置的變數:不帶給安裝程式。
const INSTALLER_OVERRIDES: [&str; 4] = ["HERDR_INSTALL_DIR", "HERDR_MANIFEST_URL", "HERDR_CHANNEL", "HERDR_EXPECTED_BUILD_ID"];
/// 主機服務若是從 herdr 的 Pane 啟動的,這些變數會讓新的伺服器以為自己在 herdr 裡面。
pub(crate) const NESTED_VARIABLES: [&str; 5] = ["HERDR_BIN_PATH", "HERDR_ENV", "HERDR_PANE_ID", "HERDR_TAB_ID", "HERDR_WORKSPACE_ID"];

/// 取得官方安裝腳本。正式是 [`OfficialInstaller`](固定網址),測試換成假腳本。
pub trait InstallerSource: Send + Sync + std::fmt::Debug {
    /// 阻塞呼叫;網址由實作決定,呼叫端不能指定。
    fn fetch(&self, platform: Platform) -> Result<Vec<u8>, FetchError>;
}

/// 下載安裝腳本失敗的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    Network(String),
    Incomplete(String),
}

/// herdr 官方安裝程式。
#[derive(Debug, Clone, Copy, Default)]
pub struct OfficialInstaller;

impl InstallerSource for OfficialInstaller {
    fn fetch(&self, platform: Platform) -> Result<Vec<u8>, FetchError> {
        let url = installer_url(platform);
        let script = download(url, DOWNLOAD_TIMEOUT, MAXIMUM_SCRIPT_BYTES)?;
        if !script_is_complete(platform, &script) {
            return Err(FetchError::Incomplete(format!("{url}: the downloaded script is not complete")));
        }
        Ok(script)
    }
}

/// 只走 HTTPS、不跟轉址;最多讀 `limit` bytes。
pub(crate) fn download(url: &str, timeout: Duration, limit: u64) -> Result<Vec<u8>, FetchError> {
    let network = |error: String| FetchError::Network(format!("{url}: {error}"));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .https_only(true)
        // 只認固定網址,不跟著轉址。
        .max_redirects(0)
        .user_agent(concat!("purrdr-host-service/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|error| network(error.to_string()))?;
    if response.status().as_u16() != 200 {
        return Err(network(format!("HTTP {}", response.status())));
    }
    // 兩種標頭都沒有時,傳到一半斷線看起來也像傳完了。
    let framed = ["content-length", "transfer-encoding"]
        .iter()
        .any(|name| response.headers().contains_key(*name));
    let mut content = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit)
        .read_to_end(&mut content)
        .map_err(|error| FetchError::Incomplete(format!("{url}: {error}")))?;
    if !framed {
        return Err(FetchError::Incomplete(format!("{url}: the download is not complete")));
    }
    Ok(content)
}

fn installer_url(platform: Platform) -> &'static str {
    match platform {
        Platform::Unix => UNIX_INSTALLER_URL,
        Platform::Windows => WINDOWS_INSTALLER_URL,
    }
}

/// 下載到的是不是整份腳本(而不是錯誤頁或半截)。Unix 的安裝程式把內容包在函式裡,最後一行才呼叫。
fn script_is_complete(platform: Platform, script: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(script) else {
        return false;
    };
    let text = text.trim_start_matches('\u{feff}').trim();
    match platform {
        Platform::Unix => text.starts_with("#!") && text.ends_with("\nmain \"$@\""),
        Platform::Windows => !text.is_empty() && !text.starts_with('<') && (text.len() as u64) < MAXIMUM_SCRIPT_BYTES,
    }
}

#[derive(Debug, Clone)]
pub struct HerdrSetupOptions {
    pub installer: Arc<dyn InstallerSource>,
    /// 查 herdr 最新版本的地方。
    pub releases: Arc<dyn HerdrReleases>,
    /// 安裝程式與 herdr 伺服器看到的 `HOME`;None 沿用主機服務的(正式執行)。
    pub home: Option<PathBuf>,
    /// 安裝程式執行期限。
    pub install_timeout: Duration,
    /// 啟動後等 herdr 回應的期限。
    pub start_timeout: Duration,
    /// 以 `systemd-run` 把 herdr 放進自己的 unit。預設:Linux 且主機服務自己跑在 systemd 底下;
    /// 測試關掉,不在執行測試的機器上建立 unit。
    pub systemd_run: bool,
    /// 取使用者 PATH 用的登入 Shell;None 依主機服務的環境。
    pub login_shell: Option<PathBuf>,
    /// 登入 Shell 的期限。
    pub login_timeout: Duration,
    /// 失敗後這麼久之內的要求不重跑,回上次的結果。
    pub retry_interval: Duration,
    pub clock: Clock,
}

/// 單調時鐘;測試換掉。
#[derive(Clone)]
pub struct Clock(pub Arc<dyn Fn() -> Instant + Send + Sync>);

impl std::fmt::Debug for Clock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Clock")
    }
}

impl Default for HerdrSetupOptions {
    fn default() -> Self {
        HerdrSetupOptions {
            installer: Arc::new(OfficialInstaller),
            releases: Arc::new(OfficialReleases),
            home: None,
            install_timeout: Duration::from_secs(300),
            start_timeout: Duration::from_secs(20),
            systemd_run: cfg!(target_os = "linux") && std::env::var_os("INVOCATION_ID").is_some(),
            login_shell: None,
            login_timeout: Duration::from_secs(10),
            retry_interval: Duration::from_secs(10),
            clock: Clock(Arc::new(Instant::now)),
        }
    }
}

/// 目前(或最後一次)的安裝與啟動進度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub phase: HerdrSetupPhase,
    pub failure: Option<HerdrSetupFailure>,
    pub detail: Option<String>,
}

impl Progress {
    fn at(phase: HerdrSetupPhase) -> Progress {
        Progress {
            phase,
            failure: None,
            detail: None,
        }
    }
}

const CANNOT_TELL: &str = "cannot tell whether herdr is installed (other: an install location cannot be inspected)";
const NOT_ANSWERING: &str = "cannot tell whether herdr is running (other: its socket does not answer)";

struct Failure {
    code: HerdrSetupFailure,
    detail: String,
}

fn failure(code: HerdrSetupFailure, detail: impl Into<String>) -> Failure {
    Failure { code, detail: detail.into() }
}

/// 找到的 herdr 不能用(或判斷不了)的原因類別;`detail` 寫給使用者看。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// 沒有執行權限。
    NotExecutable,
    /// 架構不符,或根本不是程式。
    WrongFormat,
    /// 被系統擋下(隔離屬性、noexec、權限政策、防毒)。
    Blocked,
    TimedOut,
    StartFailed,
    Other,
}

impl Unusable {
    pub fn describe(self) -> &'static str {
        match self {
            Unusable::NotExecutable => "no execute permission",
            Unusable::WrongFormat => "wrong architecture or not a program",
            Unusable::Blocked => "blocked by the system",
            Unusable::TimedOut => "timed out",
            Unusable::StartFailed => "failed to start",
            Unusable::Other => "other",
        }
    }
}

/// `herdr --version` 的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Runs,
    /// 確定是壞的(非零結束碼、不是可執行的格式)。
    Broken(Unusable),
    /// 判斷不了(逾時、開不起來、被信號結束、被系統擋下)。
    Undetermined(Unusable),
}

/// 安裝位置上的東西該怎麼辦。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallDecision {
    /// 已經能用,不執行安裝程式。
    Installed,
    Install,
    /// 我們裝到一半留下的:重跑安裝程式。
    Reinstall,
    /// 不動它,回失敗。
    KeepAndFail,
}

/// `interrupted`:有我們裝到一半的記號;`target`:安裝位置上的檔案,None 是什麼都沒有。
/// 只有確定不存在,或確定是我們中斷的安裝留下的壞檔,才會執行安裝程式。
pub fn decide(interrupted: bool, target: Option<Probe>) -> InstallDecision {
    match (target, interrupted) {
        (None, _) => InstallDecision::Install,
        (Some(Probe::Runs), _) => InstallDecision::Installed,
        (Some(Probe::Broken(_)), true) => InstallDecision::Reinstall,
        (Some(Probe::Broken(_)), false) | (Some(Probe::Undetermined(_)), _) => InstallDecision::KeepAndFail,
    }
}

/// 安裝程式跑完(成功、失敗或逾時)後記號要不要留著:安裝位置上可能有我們留下的壞檔才留。
/// 沒有東西或能執行就清掉,免得日後別人放的壞檔被當成我們的。主機服務中途被結束時走不到這裡,記號自然留著。
pub fn keeps_marker(after: Option<Probe>) -> bool {
    matches!(after, Some(Probe::Broken(_) | Probe::Undetermined(_)))
}

/// herdr 能不能用:全服務只有這裡判斷(`purrdr status` 也用它)。
pub async fn readiness(herdr: &HerdrClient, cli: &HerdrCli) -> HerdrReadiness {
    match herdr.request("ping", json!({})).await {
        Ok(_) => HerdrReadiness::Ready,
        Err(failure) => readiness_after(herdr, cli, &failure).await,
    }
}

/// 已經知道 `ping` 失敗時的判斷;不再問一次 herdr(卡住的 herdr 每問一次要等到逾時)。
pub async fn readiness_after(herdr: &HerdrClient, cli: &HerdrCli, failure: &HerdrFailure) -> HerdrReadiness {
    if !matches!(failure, HerdrFailure::Unreachable(_) | HerdrFailure::Unavailable(_)) || !herdr.nobody_listening().await {
        return HerdrReadiness::Unknown;
    }
    match locate_runnable(cli).await {
        Located::Found(_) => HerdrReadiness::NotRunning,
        Located::Missing => HerdrReadiness::NotInstalled,
        Located::Unknown(_) => HerdrReadiness::Unknown,
    }
}

/// 這台主機確定沒有 herdr:找不到任何 herdr 檔案,也沒有東西在聽它的 socket。查不了的位置不算沒裝。
/// 只看檔案與 socket,不執行任何程式(共用的部分每次請求都可能問)。
pub(crate) async fn is_absent(herdr: Option<&HerdrClient>, cli: &HerdrCli) -> bool {
    let found = cli.candidates();
    if !found.files.is_empty() || !found.unrunnable.is_empty() || found.unknown {
        return false;
    }
    // 沒給 client 就查不了 socket,不算沒裝。
    match herdr {
        Some(herdr) => herdr.nobody_listening().await,
        None => false,
    }
}

/// 已安裝、能執行的 herdr CLI 的版本。
pub(crate) async fn installed_version(cli: &HerdrCli) -> Option<String> {
    match locate_runnable(cli).await {
        Located::Found(program) => cli.probes().version(&program),
        Located::Missing | Located::Unknown(_) => None,
    }
}

/// 找能執行的 herdr 的結果。
#[derive(Debug)]
pub(crate) enum Located {
    Found(PathBuf),
    /// 確定沒裝(或只有我們裝到一半的):只有這個結果可以安裝。
    Missing,
    /// 判斷不了;有說明時是哪個檔案擋著。
    Unknown(Option<String>),
}

fn left_untouched(path: &Path, why: Unusable) -> String {
    format!(
        "{} already exists but cannot be run ({}); it was left untouched",
        path.display(),
        why.describe()
    )
}

/// 第一個能執行的 herdr。查找位置上有別的叫 herdr 的檔案跑不起來時,不當成沒裝。
pub(crate) async fn locate_runnable(cli: &HerdrCli) -> Located {
    let candidates = cli.candidates();
    let mut blocked = candidates.unrunnable.first().map(|path| left_untouched(path, Unusable::NotExecutable));
    for program in candidates.files {
        match probe(cli, &program).await {
            Probe::Runs => return Located::Found(program),
            state if decide(cli.interrupted_marker(&program).is_some(), Some(state)) == InstallDecision::Reinstall => {}
            Probe::Broken(why) | Probe::Undetermined(why) => {
                blocked.get_or_insert_with(|| left_untouched(&program, why));
            }
        }
    }
    match blocked {
        None if !candidates.unknown => Located::Missing,
        detail => Located::Unknown(detail),
    }
}

/// `herdr --version`;成功過且檔案沒變就不再執行。
async fn probe(cli: &HerdrCli, program: &Path) -> Probe {
    let probes = cli.probes();
    // 執行前取識別:執行中被換掉的話,下一次會重跑。
    let identity = FileIdentity::of(program);
    if identity.is_some_and(|identity| probes.ran(program, identity)) {
        return Probe::Runs;
    }
    let (result, version) = run_version(program, cli.home(), probes.timeout).await;
    if result == Probe::Runs
        && let Some(identity) = identity
    {
        probes.record(program, identity, version);
    }
    result
}

async fn run_version(program: &Path, home: Option<&Path>, timeout: Duration) -> (Probe, Option<String>) {
    let mut version = None;
    let result = match version_command::run(program, timeout, |command| isolate(command, home)).await {
        Outcome::Exited(status, output) if status.success() => {
            version = version_command::version_in(&output);
            Probe::Runs
        }
        Outcome::Exited(status, _) if status.code().is_some() => Probe::Broken(Unusable::StartFailed),
        // 沒有結束碼是被信號結束(例如記憶體不足),不代表檔案壞了。
        Outcome::Exited(..) | Outcome::Lost => Probe::Undetermined(Unusable::Other),
        Outcome::TimedOut => Probe::Undetermined(Unusable::TimedOut),
        Outcome::NotStarted(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => return (Probe::Undetermined(Unusable::StartFailed), None),
        Outcome::NotStarted(error) => spawn_failure(&error),
    };
    (blame_quarantine(result, quarantined(program)), version)
}

/// 開不起來的原因:只有「不是可執行的格式」確定是檔案壞了;資源不足等都是判斷不了。
fn spawn_failure(error: &std::io::Error) -> Probe {
    let code = error.raw_os_error();
    // Windows:ERROR_BAD_FORMAT、ERROR_BAD_EXE_FORMAT、ERROR_EXE_MACHINE_TYPE_MISMATCH。
    #[cfg(windows)]
    let (bad_format, blocked) = (
        matches!(code, Some(11 | 193 | 216)),
        // ERROR_VIRUS_INFECTED、ERROR_ACCESS_DISABLED_BY_POLICY、應用程式控制政策。
        matches!(code, Some(225 | 1260 | 4551)),
    );
    #[cfg(unix)]
    let (bad_format, blocked) = (code == Some(libc::ENOEXEC), false);
    #[cfg(target_os = "macos")]
    let bad_format = bad_format || code == Some(libc::EBADARCH);
    if bad_format {
        Probe::Broken(Unusable::WrongFormat)
    } else if blocked || error.kind() == std::io::ErrorKind::PermissionDenied {
        Probe::Undetermined(Unusable::Blocked)
    } else {
        Probe::Undetermined(Unusable::StartFailed)
    }
}

/// 判斷不了而檔案帶著隔離屬性:是 Gatekeeper 擋的。
fn blame_quarantine(result: Probe, quarantined: bool) -> Probe {
    match result {
        Probe::Undetermined(_) if quarantined => Probe::Undetermined(Unusable::Blocked),
        result => result,
    }
}

fn quarantined(program: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut value = [0u8; 256];
        rustix::fs::getxattr(program, "com.apple.quarantine", &mut value).is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = program;
        false
    }
}

/// 家目錄換掉時(測試),子程序不可再經其他變數指回真正的家目錄。
pub(crate) fn isolate(command: &mut std::process::Command, home: Option<&Path>) {
    isolate_from(command, home, std::env::vars_os().map(|(name, _)| name));
}

fn isolate_from(command: &mut std::process::Command, home: Option<&Path>, variables: impl Iterator<Item = std::ffi::OsString>) {
    let Some(home) = home else { return };
    command.env("HOME", home).env_remove("ZDOTDIR");
    for name in variables {
        let text = name.to_string_lossy();
        // XDG_RUNTIME_DIR 不在家目錄裡,systemd 要它。
        if text.starts_with("XDG_") && text != "XDG_RUNTIME_DIR" {
            command.env_remove(&name);
        }
    }
}

/// 把我們裝到一半留下的壞檔搬到 `directory`(不覆蓋,可放回原位)。放在安裝資料夾外:官方腳本會清它自己的資料夾。
fn set_aside(broken: &Path, directory: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    for number in 1..=1000 {
        let to = directory.join(format!("herdr-{number}.exe"));
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let copied = std::fs::File::open(broken)
            .and_then(|mut from| std::io::copy(&mut from, &mut file))
            .and_then(|_| file.sync_all())
            .and_then(|()| std::fs::remove_file(broken));
        if let Err(error) = copied {
            let _ = std::fs::remove_file(&to);
            return Err(error);
        }
        return Ok(to);
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// 使用者家目錄下放鎖與記號的位置。
pub(crate) fn setup_home(options: &HerdrSetupOptions) -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    options.home.clone().or_else(|| variable(name))
}

fn variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// 官方安裝程式裝到哪裡。
fn install_target(options: &HerdrSetupOptions, platform: Platform) -> Option<PathBuf> {
    match platform {
        Platform::Unix => setup_home(options).map(|home| home.join(".local").join("bin").join("herdr")),
        Platform::Windows => options
            .home
            .clone()
            .or_else(|| variable("LOCALAPPDATA"))
            .map(|local| local.join("Programs").join("Herdr").join("bin").join("herdr.exe")),
    }
}

fn marker_path(home: &Path) -> PathBuf {
    home.join(".purrdr").join("herdr-setup.installing")
}

/// 只有 Windows 有「裝到一半」:Unix 先裝到暫存資料夾,正式位置不會出現半個檔案。
pub fn interrupted_install(options: &HerdrSetupOptions) -> Option<InterruptedInstall> {
    if !cfg!(windows) {
        return None;
    }
    Some(InterruptedInstall {
        marker: marker_path(&setup_home(options)?),
        target: install_target(options, Platform::Windows)?,
    })
}

pub(crate) fn hide_window(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// 整台主機同時只有一份安裝與啟動:`<家目錄>/.purrdr/herdr-setup.lock`。
/// Unix 的安裝程式繼承這個鎖(接在它的 stdin),主機服務被結束後它還在跑時鎖也還在。
#[derive(Debug)]
pub struct SetupLock(Option<std::fs::File>);

impl SetupLock {
    fn path(home: &Path) -> PathBuf {
        home.join(".purrdr").join("herdr-setup.lock")
    }

    /// `Ok(None)`:別人拿著。
    pub fn try_acquire(home: &Path) -> std::io::Result<Option<SetupLock>> {
        std::fs::create_dir_all(home.join(".purrdr"))?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(SetupLock::path(home))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(SetupLock(Some(file)))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    /// 這台主機上有沒有進行中的安裝或啟動(主機服務的更新要等它)。鎖不了時當作沒有;沒裝過就不建立任何東西。
    pub fn held(home: &Path) -> bool {
        SetupLock::path(home).is_file() && matches!(SetupLock::try_acquire(home), Ok(None))
    }

    /// 給安裝程式當 stdin:鎖檔是空的,讀到就是 EOF。
    pub(crate) fn stdin(&self) -> std::io::Result<Stdio> {
        match &self.0 {
            Some(file) if cfg!(unix) => file.try_clone().map(Stdio::from),
            _ => Ok(Stdio::null()),
        }
    }
}

impl Drop for SetupLock {
    // 明確解鎖:剛好在 fork 與 exec 之間的其他子行程帶著這個 fd 時,只關檔不會立刻放開。
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            let _ = file.unlock();
        }
    }
}

/// 代為安裝與啟動 herdr。同一時間只跑一個;工作不掛在任何一條連線上,斷線後繼續。
#[derive(Debug, Clone)]
pub struct HerdrSetup {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    herdr: HerdrClient,
    cli: HerdrCli,
    options: HerdrSetupOptions,
    state_directory: PathBuf,
    progress: Mutex<Progress>,
    /// 判斷狀態到記下「進行中」之間只讓一個要求通過。
    beginning: tokio::sync::Mutex<()>,
    failed_at: Mutex<Option<Instant>>,
}

impl HerdrSetup {
    pub fn new(herdr: HerdrClient, cli: HerdrCli, options: HerdrSetupOptions, state_directory: PathBuf) -> Self {
        HerdrSetup {
            shared: Arc::new(Shared {
                herdr,
                cli,
                options,
                state_directory,
                progress: Mutex::new(Progress::at(HerdrSetupPhase::Idle)),
                beginning: tokio::sync::Mutex::new(()),
                failed_at: Mutex::new(None),
            }),
        }
    }

    pub fn progress(&self) -> Progress {
        self.shared.progress.lock().unwrap().clone()
    }

    /// 開始讓 herdr 可用(需要的部分);已在進行中就回它的進度,剛失敗過回上次的結果。
    pub async fn begin(&self) -> Progress {
        let shared = &self.shared;
        let _beginning = shared.beginning.lock().await;
        let current = self.progress();
        if matches!(current.phase, HerdrSetupPhase::Installing | HerdrSetupPhase::Starting) {
            return current;
        }
        let phase = match readiness(&shared.herdr, &shared.cli).await {
            HerdrReadiness::Ready => return shared.set(Progress::at(HerdrSetupPhase::Done)),
            HerdrReadiness::NotInstalled => HerdrSetupPhase::Installing,
            HerdrReadiness::NotRunning => HerdrSetupPhase::Starting,
            HerdrReadiness::Unknown | HerdrReadiness::Unrecognized => {
                let detail = if !shared.herdr.nobody_listening().await {
                    NOT_ANSWERING.into()
                } else {
                    match locate_runnable(&shared.cli).await {
                        Located::Unknown(Some(detail)) => detail,
                        _ => CANNOT_TELL.into(),
                    }
                };
                return shared.set(shared.failed(failure(HerdrSetupFailure::Other, detail)));
            }
        };
        let failed_at = *shared.failed_at.lock().unwrap();
        if current.phase == HerdrSetupPhase::Failed
            && failed_at.is_some_and(|at| (shared.options.clock.0)().saturating_duration_since(at) < shared.options.retry_interval)
        {
            return current;
        }
        let lock = match shared.home().map(|home| SetupLock::try_acquire(&home)) {
            Some(Ok(Some(lock))) => lock,
            // 別的主機服務,或重啟前還沒跑完的安裝程式拿著:不記成失敗時間,它結束後可以直接再按。
            Some(Ok(None)) => {
                return shared.set(Progress {
                    phase: HerdrSetupPhase::Failed,
                    failure: Some(HerdrSetupFailure::Other),
                    detail: Some("another herdr setup is still running on this computer".into()),
                });
            }
            Some(Err(error)) => return shared.set(shared.failed(failure(io_failure(&error), error.to_string()))),
            None => return shared.set(shared.failed(failure(HerdrSetupFailure::Other, "cannot find the home directory"))),
        };
        let next = shared.set(Progress::at(phase));
        let shared = shared.clone();
        tokio::spawn(async move {
            let outcome = match shared.run(&lock).await {
                Ok(()) => Progress::at(HerdrSetupPhase::Done),
                Err(failure) => shared.failed(failure),
            };
            // 先放開鎖再公布結果:看到結束就能再要求。
            drop(lock);
            shared.set(outcome);
        });
        next
    }
}

impl Shared {
    fn set(&self, progress: Progress) -> Progress {
        *self.progress.lock().unwrap() = progress.clone();
        progress
    }

    /// 記下失敗時間;`detail` 整理後才存。
    fn failed(&self, failure: Failure) -> Progress {
        *self.failed_at.lock().unwrap() = Some((self.options.clock.0)());
        Progress {
            phase: HerdrSetupPhase::Failed,
            failure: Some(failure.code),
            detail: Some(sanitize(&failure.detail, self.home().as_deref())),
        }
    }

    async fn run(&self, lock: &SetupLock) -> Result<(), Failure> {
        let program = match locate_runnable(&self.cli).await {
            Located::Found(program) => {
                // 已經能用了:舊記號不可讓日後壞掉的檔案被當成我們裝的。
                if let Some(marker) = self.cli.interrupted_marker(&program) {
                    let _ = std::fs::remove_file(marker);
                }
                program
            }
            Located::Unknown(detail) => return Err(failure(HerdrSetupFailure::Other, detail.unwrap_or_else(|| CANNOT_TELL.into()))),
            Located::Missing => {
                let output = self.install(lock).await?;
                match locate_runnable(&self.cli).await {
                    Located::Found(program) => program,
                    _ => {
                        return Err(failure(
                            HerdrSetupFailure::Other,
                            format!("the installer finished but herdr was not found\n{output}"),
                        ));
                    }
                }
            }
        };
        self.set(Progress::at(HerdrSetupPhase::Starting));
        self.start(&program).await
    }

    fn home(&self) -> Option<PathBuf> {
        setup_home(&self.options)
    }

    /// 官方安裝程式放 herdr 的位置。
    /// 回傳安裝程式的輸出。
    async fn install(&self, lock: &SetupLock) -> Result<String, Failure> {
        let platform = Platform::current();
        let io = |error: std::io::Error| failure(io_failure(&error), error.to_string());
        let no_home = || failure(HerdrSetupFailure::Other, "cannot find the home directory");
        let target = install_target(&self.options, platform).ok_or_else(no_home)?;
        // Windows 的官方安裝程式自己管理安裝位置(不能先裝到別處);只有我們裝到一半被中斷的才讓它重跑。
        let marker = marker_path(&self.home().ok_or_else(no_home)?);
        let existing = match std::fs::symlink_metadata(&target) {
            Ok(_) => Some(probe(&self.cli, &target).await),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(failure(HerdrSetupFailure::Permission, format!("{}: {error}", target.display()))),
        };
        let decision = decide(platform == Platform::Windows && marker.is_file(), existing);
        match (decision, existing) {
            (InstallDecision::Installed, _) => return Ok(String::new()),
            (InstallDecision::KeepAndFail, Some(Probe::Broken(why) | Probe::Undetermined(why))) => {
                return Err(failure(HerdrSetupFailure::Other, left_untouched(&target, why)));
            }
            _ => {}
        }
        let installer = self.options.installer.clone();
        let script = tokio::task::spawn_blocking(move || installer.fetch(platform))
            .await
            .map_err(|error| failure(HerdrSetupFailure::Other, error.to_string()))?
            .map_err(|error| match error {
                FetchError::Network(detail) => failure(HerdrSetupFailure::Network, detail),
                FetchError::Incomplete(detail) => failure(HerdrSetupFailure::Verification, detail),
            })?;
        let directory = temporary_directory(&std::env::temp_dir(), "purrdr-herdr-setup-").map_err(io)?;
        let result = match platform {
            Platform::Unix => self.install_staged(lock, &directory, &script, &target).await,
            Platform::Windows => match std::fs::write(&marker, "") {
                Err(error) => Err(io(error)),
                Ok(()) => {
                    // 官方腳本會先執行既有的 herdr,壞檔在原位會讓它中止。
                    let aside = match decision {
                        InstallDecision::Reinstall => {
                            let keep = marker.with_file_name("herdr-broken");
                            Some(set_aside(&target, &keep).map_err(io))
                        }
                        _ => None,
                    };
                    let result = match aside {
                        Some(Err(error)) => Err(error),
                        aside => {
                            let note = aside
                                .and_then(Result::ok)
                                .map(|path| format!("\nthe previous herdr that did not run was moved to {}", path.display()));
                            self.run_installer(lock, platform, &directory, &script, None).await.map_err(|mut error| {
                                error.detail.push_str(note.as_deref().unwrap_or_default());
                                error
                            })
                        }
                    };
                    let after = match std::fs::symlink_metadata(&target) {
                        Ok(_) => Some(probe(&self.cli, &target).await),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        Err(_) => Some(Probe::Undetermined(Unusable::Other)),
                    };
                    if !keeps_marker(after) {
                        let _ = std::fs::remove_file(&marker);
                    }
                    result
                }
            },
        };
        let _ = std::fs::remove_dir_all(&directory);
        result
    }

    /// 裝到安裝位置旁的暫存資料夾,能執行才放到正式位置。
    async fn install_staged(&self, lock: &SetupLock, directory: &Path, script: &[u8], target: &Path) -> Result<String, Failure> {
        let io = |error: std::io::Error| failure(io_failure(&error), format!("{}: {error}", target.display()));
        let parent = target.parent().expect("安裝位置在資料夾裡");
        std::fs::create_dir_all(parent).map_err(io)?;
        // 拿著鎖:別的暫存資料夾都是中斷留下的。
        for entry in std::fs::read_dir(parent).map_err(io)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with(STAGING_PREFIX) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        let staging = temporary_directory(parent, STAGING_PREFIX).map_err(io)?;
        let result = async {
            let output = self.run_installer(lock, Platform::Unix, directory, script, Some(&staging)).await?;
            let staged = staging.join("herdr");
            if run_version(&staged, self.cli.home(), self.cli.probes().timeout).await.0 != Probe::Runs {
                return Err(failure(
                    HerdrSetupFailure::Other,
                    format!("the installer did not produce a herdr that runs\n{output}"),
                ));
            }
            publish(&staged, target).map_err(io)?;
            Ok(output)
        }
        .await;
        let _ = std::fs::remove_dir_all(&staging);
        result
    }

    async fn run_installer(
        &self,
        lock: &SetupLock,
        platform: Platform,
        directory: &Path,
        script: &[u8],
        install_directory: Option<&Path>,
    ) -> Result<String, Failure> {
        let io = |error: std::io::Error| failure(io_failure(&error), error.to_string());
        let path = directory.join(match platform {
            Platform::Unix => "install.sh",
            Platform::Windows => "install.ps1",
        });
        std::fs::write(&path, script).map_err(io)?;
        let log_path = directory.join("output.log");
        let log = std::fs::File::create(&log_path).map_err(io)?;
        let mut command = installer_command(platform, &path, self.options.home.as_deref(), install_directory);
        command
            .current_dir(directory)
            .stdin(lock.stdin().map_err(io)?)
            .stdout(log.try_clone().map_err(io)?)
            .stderr(log);
        let mut child = tokio::process::Command::from(command).kill_on_drop(true).spawn().map_err(io)?;
        match tokio::time::timeout(self.options.install_timeout, child.wait()).await {
            Ok(Ok(status)) => {
                let output = tail(&log_path);
                if status.success() {
                    Ok(output)
                } else {
                    Err(failure(classify(&output), format!("{output}\ninstaller {status}")))
                }
            }
            Ok(Err(error)) => Err(io(error)),
            Err(_) => {
                kill_tree(&mut child).await;
                Err(failure(HerdrSetupFailure::Timeout, format!("{}\ninstaller timed out", tail(&log_path))))
            }
        }
    }

    /// 以背景伺服器啟動,等它回應。
    async fn start(&self, program: &Path) -> Result<(), Failure> {
        let start_failed = |detail: String| failure(HerdrSetupFailure::StartFailed, detail);
        let log_path = self.state_directory.join("herdr-server.log");
        let mut arguments = self.cli.leading_arguments();
        arguments.push("server".to_owned());
        let home = self.home();
        let environment = Environment {
            home: home.as_deref(),
            isolated_home: self.options.home.as_deref(),
            search_path: self.login_path(home.as_deref()).await,
        };
        let mut child = spawn_server(program, &arguments, environment, &log_path, self.options.systemd_run)
            .map_err(|error| start_failed(format!("cannot start {}: {error}", program.display())))?;
        let deadline = tokio::time::Instant::now() + self.options.start_timeout;
        let result = loop {
            if self.herdr.request("ping", json!({})).await.is_ok() {
                break Ok(());
            }
            if let Some(child) = child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
                && !status.success()
            {
                break Err(start_failed(format!("{}\nherdr server {status}", tail(&log_path))));
            }
            if tokio::time::Instant::now() >= deadline {
                break Err(start_failed(format!("{}\nherdr server did not answer", tail(&log_path))));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        // 伺服器繼續跑;結束時收掉它的程序表項目。
        if let Some(mut child) = child {
            std::thread::spawn(move || child.wait());
        }
        result
    }

    /// 使用者登入 Shell 的 PATH:背景服務的 PATH 很短,Linux 的 herdr Pane 不是登入 Shell,
    /// 不帶就找不到寫在 profile 裡的工具。取不到就沿用主機服務的。
    async fn login_path(&self, home: Option<&Path>) -> Option<std::ffi::OsString> {
        if !cfg!(unix) {
            return None;
        }
        let shell = self.options.login_shell.clone().unwrap_or_else(|| crate::login_shell::resolve_from_process().0);
        let mut command = std::process::Command::new(shell);
        command
            .args(["-l", "-c", PRINT_ENVIRONMENT])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped());
        if let Some(home) = home {
            command.env("HOME", home).current_dir(home);
        }
        isolate(&mut command, self.options.home.as_deref());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = tokio::process::Command::from(command).spawn().ok()?;
        let mut stdout = child.stdout.take()?;
        let mut output = Vec::new();
        // 讀到結束標記就完成,不等 EOF:profile 啟動的背景程序可能一直佔著 stdout,它不是我們的,不可收掉。
        let finished = tokio::time::timeout(self.options.login_timeout, read_environment(&mut child, &mut stdout, &mut output)).await;
        let Ok(complete) = finished else {
            kill_tree(&mut child).await;
            return None;
        };
        // 之後的輸出照收照丟(背景程序寫進來才不會收到 SIGPIPE),Shell 卡在登出腳本才收掉。
        let limit = self.options.login_timeout;
        tokio::spawn(async move {
            let drain = async { tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await };
            let reap = async {
                if tokio::time::timeout(limit, child.wait()).await.is_err() {
                    kill_tree(&mut child).await;
                }
            };
            tokio::join!(drain, reap)
        });
        complete.then(|| search_path_of(&output))?
    }
}

/// 讀到結束標記回 true;Shell 沒印出標記就結束回 false。
async fn read_environment(child: &mut tokio::process::Child, stdout: &mut tokio::process::ChildStdout, output: &mut Vec<u8>) -> bool {
    let mut chunk = [0; 4096];
    let mut exited = false;
    loop {
        if environment_complete(output) {
            return true;
        }
        tokio::select! {
            biased;
            read = stdout.read(&mut chunk) => match read {
                Ok(0) | Err(_) => return false,
                Ok(length) => output.extend_from_slice(&chunk[..length]),
            },
            _ = child.wait(), if !exited => exited = true,
            // Shell 結束了,它印的東西都已經在 pipe 裡。
            () = tokio::time::sleep(Duration::from_millis(200)), if exited => return false,
        }
    }
}

/// `env -0` 的項目以 NUL 分隔,標記接在最後一個之後。
fn environment_complete(output: &[u8]) -> bool {
    let marker = END_OF_ENVIRONMENT.as_bytes();
    output
        .windows(marker.len())
        .enumerate()
        .any(|(at, window)| window == marker && (at == 0 || output[at - 1] == 0) && output.get(at + marker.len()) == Some(&0))
}

const END_OF_ENVIRONMENT: &str = "__purrdr_env_end__";
const PRINT_ENVIRONMENT: &str = "/usr/bin/env -0; /usr/bin/printf '__purrdr_env_end__\\0'";

/// `env -0` 輸出裡的 PATH;profile 自己印的字黏在第一個項目前面,用換行切掉。
fn search_path_of(environment: &[u8]) -> Option<std::ffi::OsString> {
    String::from_utf8_lossy(environment)
        .split('\0')
        .enumerate()
        .filter_map(|(index, entry)| {
            let entry = if index == 0 { entry.rsplit('\n').next()? } else { entry };
            entry.strip_prefix("PATH=")
        })
        .find(|path| !path.is_empty())
        .map(Into::into)
}

pub(crate) fn io_failure(error: &std::io::Error) -> HerdrSetupFailure {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => HerdrSetupFailure::Permission,
        _ => HerdrSetupFailure::Other,
    }
}

/// 依安裝程式的輸出判斷失敗原因。
pub(crate) fn classify(output: &str) -> HerdrSetupFailure {
    let output = output.to_lowercase();
    let mentions = |needles: &[&str]| needles.iter().any(|needle| output.contains(needle));
    if mentions(&["checksum", "did not match"]) {
        HerdrSetupFailure::Verification
    } else if mentions(&[
        "permission denied",
        "access is denied",
        "operation not permitted",
        "read-only file system",
        "unauthorizedaccess",
    ]) {
        HerdrSetupFailure::Permission
    } else if mentions(&["unsupported os", "unsupported architecture", "requires 64-bit", "unsupported windows"]) {
        HerdrSetupFailure::UnsupportedSystem
    } else if mentions(&[
        "can't reach",
        "download failed",
        "failed to download",
        "could not resolve",
        "couldn't connect",
        "curl: (",
    ]) {
        HerdrSetupFailure::Network
    } else {
        HerdrSetupFailure::Other
    }
}

/// 在 `parent` 下開一個只有自己能讀的新資料夾。
pub(crate) fn temporary_directory(parent: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|error| std::io::Error::other(error.to_string()))?;
    let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let directory = parent.join(format!("{prefix}{name}"));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&directory)?;
    Ok(directory)
}

/// 把驗證過的暫存檔放到正式位置;正式位置上已經有東西就失敗。兩種做法都是原子的、不覆蓋,
/// 都不支援(檔案系統沒有硬連結也沒有 no-replace rename)就回失敗。
fn publish(staged: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::File::open(staged)?.sync_all()?;
    publish_with(|from, to| std::fs::hard_link(from, to), rename_without_replacing, staged, target)?;
    #[cfg(unix)]
    if let Some(parent) = target.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn publish_with(
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
    staged: &Path,
    target: &Path,
) -> std::io::Result<()> {
    match link(staged, target) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => rename(staged, target),
        result => result,
    }
}

fn rename_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (from, to);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// `detail` 給 app 顯示:去掉控制序列、遮掉家目錄、只留結尾。
pub(crate) fn sanitize(detail: &str, home: Option<&Path>) -> String {
    let mut text = String::new();
    let mut characters = detail.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => {
                // CSI:`ESC [ … 最後一個字母`。
                if characters.next_if_eq(&'[').is_some() {
                    characters.find(|next| next.is_ascii_alphabetic());
                }
            }
            '\n' | '\t' => text.push(character),
            _ if character.is_control() => {}
            _ => text.push(character),
        }
    }
    if let Some(home) = home {
        for home in [std::fs::canonicalize(home).ok(), Some(home.to_owned())].into_iter().flatten() {
            let home = home.display().to_string();
            if home.len() > 1 {
                text = text.replace(&home, "~");
            }
        }
    }
    let skip = text.chars().count().saturating_sub(DETAIL_CHARACTERS);
    text.chars().skip(skip).collect::<String>().trim().to_owned()
}

fn installer_command(platform: Platform, script: &Path, home: Option<&Path>, install_directory: Option<&Path>) -> std::process::Command {
    let mut command = match platform {
        Platform::Unix => {
            let mut command = std::process::Command::new("/bin/sh");
            command.arg(script);
            command
        }
        Platform::Windows => {
            let mut command = std::process::Command::new("powershell.exe");
            command
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(script);
            command
        }
    };
    for name in INSTALLER_OVERRIDES {
        command.env_remove(name);
    }
    if let Some(directory) = install_directory {
        command.env("HERDR_INSTALL_DIR", directory);
    }
    hide_window(&mut command);
    isolate(&mut command, home);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// 超過期限:連安裝程式開的子程序一起結束。
/// 結束 `group` 這個程序組(以 `process_group(0)` 開的子行程編號)裡剩下的程序。
fn kill_group(group: Option<u32>) {
    #[cfg(unix)]
    if let Some(group) = group.and_then(|id| i32::try_from(id).ok()).and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = group;
}

pub(crate) async fn kill_tree(child: &mut tokio::process::Child) {
    if let Some(id) = child.id() {
        kill_group(Some(id));
        #[cfg(windows)]
        {
            let mut command = std::process::Command::new("taskkill");
            command
                .args(["/T", "/F", "/PID", &id.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            hide_window(&mut command);
            let _ = tokio::process::Command::from(command).status().await;
        }
    }
    let _ = child.kill().await;
}

/// 伺服器需要、但背景服務的環境常常沒有的變數。
fn server_environment(home: Option<&Path>, has: impl Fn(&str) -> bool) -> Vec<(&'static str, std::ffi::OsString)> {
    let mut environment = Vec::new();
    if let Some(home) = home {
        environment.push(("HOME", home.as_os_str().to_owned()));
    }
    if cfg!(unix) {
        // herdr 以 `SHELL` 開 Pane。
        if !has("SHELL") {
            environment.push(("SHELL", crate::login_shell::resolve_from_process().0.into_os_string()));
        }
        // 沒有語系設定時 Pane 裡的非 ASCII 文字會壞掉。
        if !["LC_ALL", "LC_CTYPE", "LANG"].iter().any(|name| has(name)) {
            let locale = if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" };
            environment.push(("LANG", locale.into()));
        }
    }
    environment
}

/// `systemd-run` 的參數:herdr 放進自己的 unit,主機服務的 unit 重啟或停止時不會連它一起結束。
/// `KillMode=process`:herdr 自我更新時舊程序交接給新程序後結束,新的不能被收掉。
fn systemd_run_arguments(environment: &[(String, String)], working_directory: Option<&Path>, program: &Path, arguments: &[String]) -> Vec<String> {
    let mut all: Vec<String> = ["--user", "--collect", "--quiet", "--property=KillMode=process"].map(str::to_owned).to_vec();
    if let Some(directory) = working_directory {
        all.push(format!("--working-directory={}", directory.display()));
    }
    all.extend(environment.iter().map(|(name, value)| format!("--setenv={name}={value}")));
    all.push("--".to_owned());
    all.push(program.display().to_string());
    all.extend(arguments.iter().cloned());
    all
}

/// `systemd-run` 開的 unit 不繼承主機服務的環境,這些要帶過去;`HERDR_SESSION` 與 `HERDR_SOCKET_PATH`
/// 決定伺服器聽哪個 socket(命令列的 `--session` 另外在參數裡)。
const PASSED_TO_SYSTEMD: [&str; 9] = [
    "PATH",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CONFIG_HOME",
    "HERDR_SOCKET_PATH",
    "HERDR_SESSION",
    "HERDR_CONFIG_PATH",
];

/// `systemd-run` 最常見的失敗:沒有 user bus,說清楚原因。
fn systemd_hint(stderr: &str) -> &'static str {
    if stderr.contains("Failed to connect to bus") || stderr.contains("Failed to connect to user scope bus") {
        "cannot reach this user's systemd (no user bus); log in once or run `loginctl enable-linger`\n"
    } else {
        ""
    }
}

/// 伺服器要補的環境來源。
struct Environment<'a> {
    home: Option<&'a Path>,
    /// 只有測試換掉家目錄時有值。
    isolated_home: Option<&'a Path>,
    /// 使用者登入 Shell 的 PATH。
    search_path: Option<std::ffi::OsString>,
}

/// 啟動脫離主機服務的 herdr 伺服器。回傳直接開出的子程序;經 `systemd-run` 時沒有。
fn spawn_server(
    program: &Path,
    arguments: &[String],
    from: Environment<'_>,
    log_path: &Path,
    systemd_run: bool,
) -> std::io::Result<Option<std::process::Child>> {
    let home = from.home;
    let mut environment = server_environment(home, |name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if let Some(search_path) = from.search_path {
        environment.push(("PATH", search_path));
    }
    // 主機服務在 systemd unit 裡時,直接開的子程序屬於同一個 cgroup,服務重啟就一起被結束。
    if systemd_run {
        let mut passed: Vec<(String, String)> = PASSED_TO_SYSTEMD
            .iter()
            .filter_map(|name| std::env::var(name).ok().map(|value| ((*name).to_owned(), value)))
            .collect();
        passed.extend(
            environment
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.to_string_lossy().into_owned())),
        );
        let output = std::process::Command::new("systemd-run")
            .args(systemd_run_arguments(&passed, home, program, arguments))
            .stdin(Stdio::null())
            .output()?;
        return if output.status.success() {
            Ok(None)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(std::io::Error::other(format!(
                "{}systemd-run {}: {stderr}",
                systemd_hint(&stderr),
                output.status
            )))
        };
    }
    let log = std::fs::File::create(log_path)?;
    let mut command = std::process::Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .envs(environment);
    for name in NESTED_VARIABLES {
        command.env_remove(name);
    }
    if let Some(home) = home {
        command.current_dir(home);
    }
    isolate(&mut command, from.isolated_home);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // launchd 停止或重啟服務時結束的是服務的 process group。
        command.process_group(0);
        command.spawn().map(Some)
    }
    #[cfg(windows)]
    {
        crate::install::system::standard_handles::stop_inheriting();
        crate::install::system::spawn_outside_job(&mut command).map(Some)
    }
}

/// 輸出檔的結尾。
pub(crate) fn tail(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(OUTPUT_TAIL_BYTES)))?;
        let mut bytes = Vec::new();
        file.take(OUTPUT_TAIL_BYTES).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_official_addresses_are_used() {
        assert_eq!(installer_url(Platform::Unix), "https://herdr.dev/install.sh");
        assert_eq!(installer_url(Platform::Windows), "https://herdr.dev/install.ps1");
    }

    #[test]
    fn a_cut_off_or_wrong_download_is_not_complete() {
        let script = b"#!/bin/sh\nset -eu\nmain() {\n  :\n}\n\nmain \"$@\"\n";
        assert!(script_is_complete(Platform::Unix, script));
        for cut in [0, 10, script.len() - 3, script.len() - 9] {
            assert!(!script_is_complete(Platform::Unix, &script[..cut]), "{cut}");
        }
        assert!(!script_is_complete(Platform::Unix, b"<!DOCTYPE html><html></html>"));
        assert!(script_is_complete(Platform::Windows, b"[CmdletBinding()]\nparam()\n"));
        assert!(!script_is_complete(Platform::Windows, b"<!DOCTYPE html>"));
        assert!(!script_is_complete(Platform::Windows, b""));
    }

    #[test]
    fn the_installer_does_not_inherit_variables_that_change_its_source_or_target() {
        let command = installer_command(Platform::Unix, Path::new("/tmp/install.sh"), None, None);
        let removed: Vec<&std::ffi::OsStr> = command.get_envs().filter(|(_, value)| value.is_none()).map(|(name, _)| name).collect();

        for name in ["HERDR_INSTALL_DIR", "HERDR_MANIFEST_URL", "HERDR_CHANNEL", "HERDR_EXPECTED_BUILD_ID"] {
            assert!(removed.contains(&std::ffi::OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn systemd_puts_the_server_in_its_own_unit_that_keeps_handed_over_processes() {
        let arguments = systemd_run_arguments(
            &[("PATH".into(), "/usr/bin".into())],
            Some(Path::new("/home/u")),
            Path::new("/home/u/.local/bin/herdr"),
            &["--session".into(), "work".into(), "server".into()],
        );

        assert_eq!(
            arguments,
            [
                "--user",
                "--collect",
                "--quiet",
                "--property=KillMode=process",
                "--working-directory=/home/u",
                "--setenv=PATH=/usr/bin",
                "--",
                "/home/u/.local/bin/herdr",
                "--session",
                "work",
                "server"
            ]
        );
    }

    #[test]
    fn a_missing_locale_and_shell_are_filled_in() {
        let names = |has: &[&str]| -> Vec<&'static str> { server_environment(None, |name| has.contains(&name)).into_iter().map(|(name, _)| name).collect() };
        if cfg!(unix) {
            assert_eq!(names(&[]), ["SHELL", "LANG"]);
            assert_eq!(names(&["SHELL", "LC_CTYPE"]), [] as [&str; 0]);
        }
    }

    #[test]
    fn the_login_shell_path_survives_profile_output_and_other_variables() {
        assert_eq!(search_path_of(b"welcome!\nPATH=/a:/b\0HOME=/h\0NOTPATH=/c\0"), Some("/a:/b".into()));
        assert_eq!(search_path_of(b"HOME=/h\0PATH=/a\0"), Some("/a".into()));
        assert_eq!(search_path_of(b"HOME=/h\0"), None);
    }

    #[test]
    fn the_configured_herdr_session_reaches_the_systemd_unit() {
        assert!(PASSED_TO_SYSTEMD.contains(&"HERDR_SESSION"));
        assert!(PASSED_TO_SYSTEMD.contains(&"HERDR_SOCKET_PATH"));
    }

    #[test]
    fn a_missing_user_bus_is_named() {
        assert!(systemd_hint("Failed to connect to bus: No medium found").contains("no user bus"));
        assert_eq!(systemd_hint("Unit already exists"), "");
    }

    #[test]
    fn detail_hides_the_home_directory_and_terminal_sequences_and_is_bounded() {
        let detail = sanitize("\u{1b}[31merror\u{1b}[0m in /home/u/.local/bin\r\n\u{7}ok", Some(Path::new("/home/u")));
        assert_eq!(detail, "error in ~/.local/bin\nok");
        assert_eq!(sanitize(&"x".repeat(9000), None).chars().count(), DETAIL_CHARACTERS);
    }

    #[cfg(unix)]
    #[test]
    fn publishing_never_replaces_what_is_already_there() {
        let directory = tempfile::tempdir().unwrap();
        let (staged, target) = (directory.path().join("staged"), directory.path().join("herdr"));
        std::fs::write(&staged, "new").unwrap();
        std::fs::write(&target, "theirs").unwrap();

        assert!(publish(&staged, &target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "theirs");
    }

    /// 硬連結不支援時的退路也不覆蓋(ADR-0040)。
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn publishing_without_hard_links_never_replaces_either() {
        let directory = tempfile::tempdir().unwrap();
        let (staged, target) = (directory.path().join("staged"), directory.path().join("herdr"));
        std::fs::write(&staged, "new").unwrap();
        std::fs::write(&target, "theirs").unwrap();
        let no_links = |_: &Path, _: &Path| Err(std::io::ErrorKind::Unsupported.into());

        assert!(publish_with(no_links, rename_without_replacing, &staged, &target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "theirs");

        std::fs::remove_file(&target).unwrap();
        publish_with(no_links, rename_without_replacing, &staged, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn only_a_missing_or_our_own_broken_install_runs_the_installer() {
        use InstallDecision::*;
        use Probe::*;
        for (interrupted, target, expected) in [
            (false, None, Install),
            (true, None, Install),
            (false, Some(Runs), Installed),
            (true, Some(Runs), Installed),
            (false, Some(Broken(Unusable::StartFailed)), KeepAndFail),
            (true, Some(Broken(Unusable::StartFailed)), Reinstall),
            (false, Some(Undetermined(Unusable::TimedOut)), KeepAndFail),
            (true, Some(Undetermined(Unusable::TimedOut)), KeepAndFail),
        ] {
            assert_eq!(decide(interrupted, target), expected, "{interrupted} {target:?}");
        }
    }

    #[test]
    fn the_marker_stays_only_when_we_may_have_left_a_broken_file() {
        for (after, expected) in [
            (None, false),
            (Some(Probe::Runs), false),
            (Some(Probe::Broken(Unusable::StartFailed)), true),
            (Some(Probe::Undetermined(Unusable::Other)), true),
        ] {
            assert_eq!(keeps_marker(after), expected, "{after:?}");
        }
    }

    #[test]
    fn spawn_failures_are_sorted_into_reasons() {
        use std::io::{Error, ErrorKind};
        let broken = Probe::Broken(Unusable::WrongFormat);
        let blocked = Probe::Undetermined(Unusable::Blocked);
        let failed = Probe::Undetermined(Unusable::StartFailed);
        #[cfg(unix)]
        let mut cases = vec![
            (Error::from_raw_os_error(libc::ENOEXEC), broken),
            (Error::from_raw_os_error(libc::EACCES), blocked),
            (Error::from_raw_os_error(libc::EPERM), blocked),
        ];
        #[cfg(target_os = "macos")]
        cases.push((Error::from_raw_os_error(libc::EBADARCH), broken));
        #[cfg(windows)]
        let mut cases: Vec<(Error, Probe)> = [11, 193, 216]
            .map(|code| (Error::from_raw_os_error(code), broken))
            .into_iter()
            .chain([5, 225, 1260, 4551].map(|code| (Error::from_raw_os_error(code), blocked)))
            .collect();
        for kind in [ErrorKind::OutOfMemory, ErrorKind::WouldBlock, ErrorKind::NotFound, ErrorKind::Other] {
            cases.push((kind.into(), failed));
        }
        for (error, expected) in cases {
            assert_eq!(spawn_failure(&error), expected, "{error:?}");
        }
    }

    #[test]
    fn quarantine_explains_only_what_could_not_be_determined() {
        for (result, quarantined, expected) in [
            (Probe::Undetermined(Unusable::Other), true, Probe::Undetermined(Unusable::Blocked)),
            (Probe::Undetermined(Unusable::TimedOut), true, Probe::Undetermined(Unusable::Blocked)),
            (Probe::Undetermined(Unusable::Other), false, Probe::Undetermined(Unusable::Other)),
            (Probe::Broken(Unusable::WrongFormat), true, Probe::Broken(Unusable::WrongFormat)),
            (Probe::Runs, true, Probe::Runs),
        ] {
            assert_eq!(blame_quarantine(result, quarantined), expected, "{result:?} {quarantined}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_quarantine_attribute_is_noticed() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(!quarantined(file.path()));
        rustix::fs::setxattr(file.path(), "com.apple.quarantine", b"0081;0;test;", rustix::fs::XattrFlags::empty()).unwrap();
        assert!(quarantined(file.path()));
    }

    #[test]
    fn every_reason_reads_differently() {
        use Unusable::*;
        let texts: std::collections::BTreeSet<_> = [NotExecutable, WrongFormat, Blocked, TimedOut, StartFailed, Other]
            .map(Unusable::describe)
            .into_iter()
            .collect();
        assert_eq!(texts.len(), 6);
    }

    #[test]
    fn setting_a_broken_file_aside_overwrites_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let (broken, keep) = (directory.path().join("herdr.exe"), directory.path().join("aside"));
        std::fs::create_dir(&keep).unwrap();
        std::fs::write(keep.join("herdr-1.exe"), "older").unwrap();
        std::fs::write(&broken, "half").unwrap();

        let to = set_aside(&broken, &keep).unwrap();

        assert!(!broken.exists());
        assert_eq!(std::fs::read_to_string(to).unwrap(), "half");
        assert_eq!(std::fs::read_to_string(keep.join("herdr-1.exe")).unwrap(), "older");
    }

    #[test]
    fn a_replaced_home_leaves_no_way_back_to_the_real_one() {
        let mut command = std::process::Command::new("herdr");
        let variables = ["XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "PATH"].map(std::ffi::OsString::from);

        isolate_from(&mut command, Some(Path::new("/test-home")), variables.into_iter());

        let changed: std::collections::BTreeMap<_, _> = command
            .get_envs()
            .map(|(name, value)| (name.to_str().unwrap(), value.and_then(|value| value.to_str())))
            .collect();
        assert_eq!(changed, [("HOME", Some("/test-home")), ("XDG_CONFIG_HOME", None), ("ZDOTDIR", None)].into());
    }

    #[test]
    fn only_a_whole_end_marker_completes_the_environment() {
        for (output, expected) in [
            (&b"PATH=/a\0__purrdr_env_end__\0"[..], true),
            (b"__purrdr_env_end__\0", true),
            (b"PATH=/a\0__purrdr_env_end__", false),
            (b"X=__purrdr_env_end__\0", false),
        ] {
            assert_eq!(environment_complete(output), expected, "{output:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_installer_left_running_keeps_the_host_lock() {
        let home = tempfile::tempdir().unwrap();
        let mut lock = SetupLock::try_acquire(home.path()).unwrap().unwrap();
        let mut installer = std::process::Command::new("/bin/sleep")
            .arg("600")
            .stdin(lock.stdin().unwrap())
            .spawn()
            .unwrap();
        // 主機服務被結束時沒有機會解鎖,只有它的 fd 被關掉。
        drop(lock.0.take());

        let while_running = SetupLock::held(home.path());
        // 先收掉再斷言:失敗時不留下程序。
        installer.kill().unwrap();
        installer.wait().unwrap();
        assert!(while_running);
        assert!(!SetupLock::held(home.path()));
    }
}

//! herdr 能不能用,以及代為安裝與啟動(raychiutw/purrdr.host#432、ADR-0040)。
//!
//! 能不能用只在 [`readiness`] 判斷:socket 有回應就是可用;沒人在聽才找執行檔,找的位置與實際執行 herdr 時相同。
//! 安裝只執行 herdr 官方固定網址的安裝程式([`OfficialInstaller`]):先下載到自己的暫存檔、確認完整再執行,
//! 有期限,已安裝時不執行。啟動的伺服器要脫離主機服務,主機服務重啟、更新、停止時不能跟著結束
//! (macOS 另開 process group;Linux 在 systemd 底下放進另一個 unit;Windows 脫離看門狗的 job)。

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::herdr_cli::{HerdrCli, Located};
use crate::herdr_client::{HerdrClient, HerdrFailure};
use crate::herdr_socket::Platform;
use crate::protocol::{HerdrReadiness, HerdrSetupFailure, HerdrSetupPhase};

const UNIX_INSTALLER_URL: &str = "https://herdr.dev/install.sh";
const WINDOWS_INSTALLER_URL: &str = "https://herdr.dev/install.ps1";
const MAXIMUM_SCRIPT_BYTES: u64 = 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// `detail` 只留原始輸出的結尾。
const DETAIL_BYTES: u64 = 4000;
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// 使用者環境裡會改變安裝程式下載來源或安裝位置的變數:不帶給安裝程式。
const INSTALLER_OVERRIDES: [&str; 4] = ["HERDR_INSTALL_DIR", "HERDR_MANIFEST_URL", "HERDR_CHANNEL", "HERDR_EXPECTED_BUILD_ID"];
/// 主機服務若是從 herdr 的 Pane 啟動的,這些變數會讓新的伺服器以為自己在 herdr 裡面。
const NESTED_VARIABLES: [&str; 5] = ["HERDR_BIN_PATH", "HERDR_ENV", "HERDR_PANE_ID", "HERDR_TAB_ID", "HERDR_WORKSPACE_ID"];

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
        let network = |error: String| FetchError::Network(format!("{url}: {error}"));
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(DOWNLOAD_TIMEOUT))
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
        let mut script = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAXIMUM_SCRIPT_BYTES)
            .read_to_end(&mut script)
            .map_err(|error| FetchError::Incomplete(format!("{url}: {error}")))?;
        if !framed || !script_is_complete(platform, &script) {
            return Err(FetchError::Incomplete(format!("{url}: the downloaded script is not complete")));
        }
        Ok(script)
    }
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
    /// 安裝程式與 herdr 伺服器看到的 `HOME`;None 沿用主機服務的(正式執行)。
    pub home: Option<PathBuf>,
    /// 安裝程式執行期限。
    pub install_timeout: Duration,
    /// 啟動後等 herdr 回應的期限。
    pub start_timeout: Duration,
    /// 以 `systemd-run` 把 herdr 放進自己的 unit。預設:Linux 且主機服務自己跑在 systemd 底下;
    /// 測試關掉,不在執行測試的機器上建立 unit。
    pub systemd_run: bool,
}

impl Default for HerdrSetupOptions {
    fn default() -> Self {
        HerdrSetupOptions {
            installer: Arc::new(OfficialInstaller),
            home: None,
            install_timeout: Duration::from_secs(300),
            start_timeout: Duration::from_secs(20),
            systemd_run: cfg!(target_os = "linux") && std::env::var_os("INVOCATION_ID").is_some(),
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

struct Failure {
    code: HerdrSetupFailure,
    detail: String,
}

fn failure(code: HerdrSetupFailure, detail: impl Into<String>) -> Failure {
    Failure { code, detail: detail.into() }
}

/// herdr 能不能用:全服務只有這裡判斷(`purrdr status` 也用它)。
pub async fn readiness(herdr: &HerdrClient, cli: &HerdrCli) -> HerdrReadiness {
    match herdr.request("ping", json!({})).await {
        Ok(_) => HerdrReadiness::Ready,
        Err(HerdrFailure::Unavailable(_)) if herdr.nobody_listening().await => match cli.find() {
            Located::Found(_) => HerdrReadiness::NotRunning,
            Located::Missing => HerdrReadiness::NotInstalled,
            Located::Unknown => HerdrReadiness::Unknown,
        },
        Err(_) => HerdrReadiness::Unknown,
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
            }),
        }
    }

    pub fn progress(&self) -> Progress {
        self.shared.progress.lock().unwrap().clone()
    }

    /// 開始讓 herdr 可用(需要的部分);已在進行中就回它的進度。
    pub async fn begin(&self) -> Progress {
        let _beginning = self.shared.beginning.lock().await;
        let current = self.progress();
        if matches!(current.phase, HerdrSetupPhase::Installing | HerdrSetupPhase::Starting) {
            return current;
        }
        let next = match readiness(&self.shared.herdr, &self.shared.cli).await {
            HerdrReadiness::Ready => Progress::at(HerdrSetupPhase::Done),
            HerdrReadiness::NotInstalled => Progress::at(HerdrSetupPhase::Installing),
            HerdrReadiness::NotRunning => Progress::at(HerdrSetupPhase::Starting),
            HerdrReadiness::Unknown | HerdrReadiness::Unrecognized => Progress {
                phase: HerdrSetupPhase::Failed,
                failure: Some(HerdrSetupFailure::Other),
                detail: Some("cannot tell whether herdr is installed or running".into()),
            },
        };
        *self.shared.progress.lock().unwrap() = next.clone();
        if matches!(next.phase, HerdrSetupPhase::Installing | HerdrSetupPhase::Starting) {
            let shared = self.shared.clone();
            tokio::spawn(async move {
                let outcome = match shared.run().await {
                    Ok(()) => Progress::at(HerdrSetupPhase::Done),
                    Err(failure) => Progress {
                        phase: HerdrSetupPhase::Failed,
                        failure: Some(failure.code),
                        detail: Some(failure.detail),
                    },
                };
                *shared.progress.lock().unwrap() = outcome;
            });
        }
        next
    }
}

impl Shared {
    async fn run(&self) -> Result<(), Failure> {
        let program = match self.cli.find() {
            Located::Found(program) => program,
            Located::Unknown => return Err(failure(HerdrSetupFailure::Other, "cannot tell whether herdr is installed")),
            Located::Missing => {
                let output = self.install().await?;
                match self.cli.find() {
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
        *self.progress.lock().unwrap() = Progress::at(HerdrSetupPhase::Starting);
        self.start(&program).await
    }

    fn variable(&self, name: &str) -> Option<PathBuf> {
        std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
    }

    fn home(&self) -> Option<PathBuf> {
        self.options.home.clone().or_else(|| self.variable("HOME"))
    }

    /// 官方安裝程式放 herdr 的位置。
    fn install_target(&self, platform: Platform) -> Option<PathBuf> {
        match platform {
            Platform::Unix => self.home().map(|home| home.join(".local").join("bin").join("herdr")),
            Platform::Windows => self
                .options
                .home
                .clone()
                .or_else(|| self.variable("LOCALAPPDATA"))
                .map(|local| local.join("Programs").join("Herdr").join("bin").join("herdr.exe")),
        }
    }

    /// 回傳安裝程式的輸出。
    async fn install(&self) -> Result<String, Failure> {
        let platform = Platform::current();
        let target = self
            .install_target(platform)
            .ok_or_else(|| failure(HerdrSetupFailure::Other, "cannot find the home directory"))?;
        match std::fs::symlink_metadata(&target) {
            Ok(_) => {
                return Err(failure(
                    HerdrSetupFailure::Other,
                    format!("{} already exists but cannot be run; it was left untouched", target.display()),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failure(HerdrSetupFailure::Permission, format!("{}: {error}", target.display()))),
        }
        let installer = self.options.installer.clone();
        let script = tokio::task::spawn_blocking(move || installer.fetch(platform))
            .await
            .map_err(|error| failure(HerdrSetupFailure::Other, error.to_string()))?
            .map_err(|error| match error {
                FetchError::Network(detail) => failure(HerdrSetupFailure::Network, detail),
                FetchError::Incomplete(detail) => failure(HerdrSetupFailure::Verification, detail),
            })?;
        let directory = private_temporary_directory().map_err(|error| failure(io_failure(&error), error.to_string()))?;
        let result = self.run_installer(platform, &directory, &script).await;
        let _ = std::fs::remove_dir_all(&directory);
        result
    }

    async fn run_installer(&self, platform: Platform, directory: &Path, script: &[u8]) -> Result<String, Failure> {
        let io = |error: std::io::Error| failure(io_failure(&error), error.to_string());
        let path = directory.join(match platform {
            Platform::Unix => "install.sh",
            Platform::Windows => "install.ps1",
        });
        std::fs::write(&path, script).map_err(io)?;
        let log_path = directory.join("output.log");
        let log = std::fs::File::create(&log_path).map_err(io)?;
        let mut command = installer_command(platform, &path, self.options.home.as_deref());
        command
            .current_dir(directory)
            .stdin(Stdio::null())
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
        let mut child = spawn_server(program, &arguments, home.as_deref(), &log_path, self.options.systemd_run)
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
}

fn io_failure(error: &std::io::Error) -> HerdrSetupFailure {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => HerdrSetupFailure::Permission,
        _ => HerdrSetupFailure::Other,
    }
}

/// 依安裝程式的輸出判斷失敗原因。
fn classify(output: &str) -> HerdrSetupFailure {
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

fn private_temporary_directory() -> std::io::Result<PathBuf> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|error| std::io::Error::other(error.to_string()))?;
    let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let directory = std::env::temp_dir().join(format!("purrdr-herdr-setup-{name}"));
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

fn installer_command(platform: Platform, script: &Path, home: Option<&Path>) -> std::process::Command {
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
    if let Some(home) = home {
        command.env("HOME", home);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// 超過期限:連安裝程式開的子程序一起結束。
async fn kill_tree(child: &mut tokio::process::Child) {
    if let Some(id) = child.id() {
        #[cfg(unix)]
        if let Some(group) = i32::try_from(id).ok().and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        #[cfg(windows)]
        let _ = tokio::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &id.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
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

/// 啟動脫離主機服務的 herdr 伺服器。回傳直接開出的子程序;經 `systemd-run` 時沒有。
fn spawn_server(program: &Path, arguments: &[String], home: Option<&Path>, log_path: &Path, systemd_run: bool) -> std::io::Result<Option<std::process::Child>> {
    let environment = server_environment(home, |name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    // 主機服務在 systemd unit 裡時,直接開的子程序屬於同一個 cgroup,服務重啟就一起被結束。
    if systemd_run {
        let mut passed: Vec<(String, String)> = [
            "PATH",
            "SHELL",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "XDG_CONFIG_HOME",
            "HERDR_SOCKET_PATH",
            "HERDR_CONFIG_PATH",
        ]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok().map(|value| (name.to_owned(), value)))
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
            Err(std::io::Error::other(format!(
                "systemd-run {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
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
fn tail(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(DETAIL_BYTES)))?;
        let mut bytes = Vec::new();
        file.take(DETAIL_BYTES).read_to_end(&mut bytes)?;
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
        let command = installer_command(Platform::Unix, Path::new("/tmp/install.sh"), None);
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
}

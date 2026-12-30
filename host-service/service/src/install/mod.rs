//! 主機服務的安裝、自動啟動與解除安裝(#62、ADR-0010)。
//!
//! 檔案都放在 `~/.purrdr/host-service/`(`~/.purrdr/` 與其他功能共用);解除安裝依安裝紀錄完整還原。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

mod autostart;
mod command;
mod command_alias;
mod herdr_shortcut;
mod replace_executable;
pub(crate) mod service_config;
pub(crate) use herdr_shortcut::herdr_config_file;
pub mod interactive;
mod location;
pub mod non_interactive;
pub mod settings;
pub mod system;
mod user_path;

pub use crate::tailscale::ServeStatus;
use crate::tailscale::{self, Tailscale};
pub use command::{report_invalid_arguments, run_command};
pub use command_alias::CommandAlias;
pub use location::{HelperLauncher, InstalledService};
use settings::yes_no;
use system::HostSystem;

use crate::herdr_cli::HerdrCli;
use crate::herdr_client::HerdrClient;
use crate::herdr_socket::{HerdrSocket, Platform, SocketEnvironment};

/// 安裝目標的作業系統。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPlatform {
    MacOs,
    Linux,
    Windows,
}

impl InstallPlatform {
    /// 這支程式執行所在的平台。
    pub fn current() -> Self {
        if cfg!(windows) {
            InstallPlatform::Windows
        } else if cfg!(target_os = "macos") {
            InstallPlatform::MacOs
        } else {
            InstallPlatform::Linux
        }
    }
}

/// herdr 伺服器的狀態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrStatus {
    Running {
        version: String,
    },
    NotRunning(String),
    NotInstalled,
    /// 無法確定(socket 連得上但沒回應、查不了執行檔)。
    Unknown(String),
}

/// `status` 指令的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostStatus {
    pub installed: bool,
    pub autostart_registered: bool,
    /// 程序消失後怎麼被帶回來(Windows 看門狗);由系統重啟的平台或沒有登記時 None。
    pub auto_restart: Option<String>,
    /// 127.0.0.1 上的埠有主機服務在聽。
    pub listening: bool,
    pub port: u16,
    /// `tailscale serve` 的 HTTPS 埠。
    pub https_port: u16,
    pub https_address: Option<String>,
    pub serve: Option<ServeStatus>,
    pub herdr: HerdrStatus,
    /// 安裝紀錄的 `auto_update`;沒有安裝時 None。
    pub auto_update: Option<bool>,
    /// 安裝紀錄的更新頻道;沒有安裝時 None。
    pub channel: Option<crate::update::Channel>,
    /// 主機服務的 log 資料夾(`host-service.log`、`update.log` 都在這裡)。
    pub log_directory: PathBuf,
    /// `running.json` 記載的程序已不存在(服務沒有正常關閉就消失了)時的上次執行。
    pub vanished_run: Option<crate::running_service::RunningService>,
}

impl std::fmt::Display for HostStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(formatter, "host service: {}", if self.installed { "installed" } else { "not installed" })?;
        writeln!(formatter, "  starts at login: {}", yes_no(self.autostart_registered))?;
        if let Some(note) = &self.auto_restart {
            writeln!(formatter, "  auto restart: {note}")?;
        }
        if let Some(auto_update) = self.auto_update {
            writeln!(formatter, "  auto update: {}", settings::on_off(auto_update))?;
        }
        if let Some(channel) = self.channel {
            writeln!(formatter, "  update channel: {channel}")?;
        }
        writeln!(formatter, "  logs: {}", self.log_directory.display())?;
        writeln!(formatter, "  listening on 127.0.0.1:{}: {}", self.port, yes_no(self.listening))?;
        if let Some(run) = &self.vanished_run {
            writeln!(
                formatter,
                "  last run: process is gone, not shut down cleanly ({})",
                crate::shutdown::describe_run(run)
            )?;
        }
        if let Some(address) = &self.https_address {
            writeln!(formatter, "  HTTPS address: {address}")?;
        }
        match &self.serve {
            Some(ServeStatus::Configured(target)) => writeln!(formatter, "tailscale serve: HTTPS {} -> {target}", self.https_port)?,
            Some(ServeStatus::NotConfigured) => writeln!(formatter, "tailscale serve: HTTPS {} not configured", self.https_port)?,
            Some(ServeStatus::Other(handlers)) => writeln!(formatter, "tailscale serve: HTTPS {} serves something else ({handlers})", self.https_port)?,
            Some(ServeStatus::Unavailable(message)) => writeln!(formatter, "tailscale serve: unknown ({message})")?,
            None => {}
        }
        match &self.herdr {
            HerdrStatus::Running { version } => write!(formatter, "herdr: running ({version})"),
            HerdrStatus::NotRunning(message) => write!(formatter, "herdr: not running ({message})"),
            HerdrStatus::NotInstalled => write!(formatter, "herdr: not installed"),
            HerdrStatus::Unknown(message) => write!(formatter, "herdr: unknown ({message})"),
        }
    }
}

/// 安裝流程需要的主機資訊。
#[derive(Debug, Clone)]
pub struct HostEnvironment {
    pub platform: InstallPlatform,
    pub home: PathBuf,
    /// `XDG_CONFIG_HOME`(Linux 的 systemd user unit 位置)。
    pub xdg_config_home: Option<PathBuf>,
    /// `HERDR_CONFIG_PATH`(herdr config.toml 的位置，優先於預設位置)。
    pub herdr_config_file: Option<PathBuf>,
    pub claude_config_directory: Option<PathBuf>,
    /// `CODEX_HOME`(Codex 的 config.toml 所在的資料夾)。
    pub codex_home: Option<PathBuf>,
    /// `APPDATA`(Windows 的 herdr config 資料夾在它底下)。
    pub app_data: Option<PathBuf>,
    /// 登入帳號(Windows 結束背景程式時只結束自己的)。
    pub user_name: Option<String>,
    /// 正在執行的執行檔。
    pub current_executable: PathBuf,
    /// 使用者的 shell(`SHELL`,macOS／Linux 決定把 PATH 寫進哪個設定檔)。
    pub shell: Option<String>,
}

impl HostEnvironment {
    /// 由環境變數建立。
    pub fn resolve(platform: InstallPlatform, variable: impl Fn(&str) -> Option<String>, current_executable: PathBuf) -> Result<Self, InstallError> {
        let non_empty = |name: &str| variable(name).filter(|value| !value.is_empty());
        let home_variable = if platform == InstallPlatform::Windows { "USERPROFILE" } else { "HOME" };
        let home = non_empty(home_variable).ok_or_else(|| InstallError::HostEnvironment(format!("{home_variable} is not set")))?;
        Ok(HostEnvironment {
            platform,
            home: PathBuf::from(home),
            xdg_config_home: non_empty("XDG_CONFIG_HOME").map(PathBuf::from),
            herdr_config_file: non_empty("HERDR_CONFIG_PATH").map(PathBuf::from),
            claude_config_directory: non_empty("CLAUDE_CONFIG_DIR").map(PathBuf::from),
            codex_home: non_empty("CODEX_HOME").map(PathBuf::from),
            app_data: non_empty("APPDATA").map(PathBuf::from),
            user_name: non_empty(if platform == InstallPlatform::Windows { "USERNAME" } else { "USER" }),
            current_executable,
            shell: non_empty("SHELL"),
        })
    }

    /// 這個行程的主機資訊。
    pub fn from_process() -> Result<Self, InstallError> {
        let current_executable = std::env::current_exe().map_err(|error| InstallError::HostEnvironment(format!("cannot find this program: {error}")))?;
        Self::resolve(InstallPlatform::current(), |name| std::env::var(name).ok(), current_executable)
    }
}

/// 安裝相關的子命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallCommand {
    Install {
        /// `--port`;沒指定時依 `PURRDR_PORT`、上次安裝、預設值。
        port: Option<u16>,
        herdr_session: Option<String>,
        /// 舊選項 `--https-port`:不再作用(HTTPS 位址改用 `purrdr tailscale set`);`Some(None)` 是沒給值或值不合法。
        https_port: Option<Option<u16>>,
        assume_yes: bool,
        /// `--json`:結果以單一 JSON 物件輸出到 stdout，隱含不詢問。
        json: bool,
        /// `--auto-update`(`Some(true)`)／`--no-auto-update`(`Some(false)`)。
        auto_update: Option<bool>,
        /// `--path`(`Some(true)`)／`--no-path`(`Some(false)`)。
        add_to_path: Option<bool>,
        /// 舊選項 `--tailscale`(`Some(true)`)／`--no-tailscale`(`Some(false)`):不再作用。
        tailscale: Option<bool>,
    },
    Uninstall,
    Status,
    /// `update [--check] [--yes]`:更新到最新版(raychiutw/purrdr.host#6)。
    Update {
        check_only: bool,
        assume_yes: bool,
        /// `--channel stable|beta`:先改更新頻道再更新。
        channel: Option<crate::update::Channel>,
        /// `--allow-downgrade`:頻道最新版比已安裝的舊也換成它(只有使用者明確要求才降版)。
        allow_downgrade: bool,
    },
    /// `version`:已安裝與最新的版本。
    Version,
    /// `auto-update on|off`。
    AutoUpdate {
        enabled: bool,
    },
}

impl InstallCommand {
    /// 第一個參數是 `install`／`uninstall`／`status`／`update`／`version` 時解析;其他交給主機服務本身。
    pub fn parse(arguments: &[String]) -> Option<Result<Self, String>> {
        let (name, options) = arguments.split_first()?;
        let command = match name.as_str() {
            "install" => Self::parse_install(options),
            "uninstall" | "status" | "version" => match options.first() {
                Some(extra) => Err(format!("unknown argument: {extra}")),
                None if name == "status" => Ok(InstallCommand::Status),
                None if name == "version" => Ok(InstallCommand::Version),
                None => Ok(InstallCommand::Uninstall),
            },
            "update" => Self::parse_update(options),
            "auto-update" => match options {
                [switch] if switch == "on" || switch == "off" => Ok(InstallCommand::AutoUpdate { enabled: switch == "on" }),
                _ => Err("usage: purrdr auto-update on|off".to_owned()),
            },
            _ => return None,
        };
        Some(command)
    }

    fn parse_update(options: &[String]) -> Result<Self, String> {
        let (mut check_only, mut assume_yes, mut allow_downgrade, mut channel) = (false, false, false, None);
        let mut remaining = options.iter();
        while let Some(option) = remaining.next() {
            match option.as_str() {
                "--check" => check_only = true,
                "--yes" => assume_yes = true,
                "--allow-downgrade" => allow_downgrade = true,
                "--channel" => {
                    let text = remaining.next().ok_or_else(|| "--channel needs a value (stable or beta)".to_owned())?;
                    channel = Some(text.parse::<crate::update::Channel>()?);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        if allow_downgrade && channel.is_none() {
            return Err("--allow-downgrade needs --channel (for example: update --channel stable --allow-downgrade)".to_owned());
        }
        Ok(InstallCommand::Update {
            check_only,
            assume_yes,
            channel,
            allow_downgrade,
        })
    }

    fn parse_install(options: &[String]) -> Result<Self, String> {
        let (mut port, mut herdr_session, mut https_port, mut assume_yes, mut json) = (None, None, None, false, false);
        let (mut auto_update, mut add_to_path, mut tailscale): (Option<bool>, Option<bool>, Option<bool>) = (None, None, None);
        // 成對開關互相矛盾時報錯，不靜默以後者為準(舊選項除外:它們沒有作用,不讓安裝失敗)。
        let pair = |slot: &mut Option<bool>, value: bool, on: &str, off: &str| match *slot {
            Some(earlier) if earlier != value => Err(format!("conflicting options: {on} and {off}")),
            _ => {
                *slot = Some(value);
                Ok(())
            }
        };
        let mut remaining = options.iter();
        while let Some(option) = remaining.next() {
            let mut value = || remaining.next().ok_or_else(|| format!("{option} needs a value"));
            match option.as_str() {
                "--port" => {
                    let text = value()?;
                    port = Some(text.parse().ok().filter(|port| *port != 0).ok_or_else(|| format!("invalid port: {text}"))?);
                }
                // 舊選項:沒給值或值不合法也不讓安裝失敗(沒有作用,提示見 #419)。
                "--https-port" => https_port = Some(remaining.next().and_then(|text| text.parse().ok()).filter(|port| *port != 0)),
                "--session" => herdr_session = Some(value()?.clone()),
                "--yes" => assume_yes = true,
                "--json" => json = true,
                "--auto-update" => pair(&mut auto_update, true, "--auto-update", "--no-auto-update")?,
                "--no-auto-update" => pair(&mut auto_update, false, "--auto-update", "--no-auto-update")?,
                "--path" => pair(&mut add_to_path, true, "--path", "--no-path")?,
                "--no-path" => pair(&mut add_to_path, false, "--path", "--no-path")?,
                "--tailscale" => tailscale = Some(true),
                "--no-tailscale" => tailscale = Some(false),
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        Ok(InstallCommand::Install {
            port,
            herdr_session,
            https_port,
            assume_yes,
            json,
            auto_update,
            add_to_path,
            tailscale,
        })
    }
}

/// `install` 的選項。
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// 參數或環境變數明確指定的設定;其餘沿用上次安裝，或用預設值。
    pub requested: settings::RequestedSettings,
    /// 放下載的執行檔的資料夾。
    pub source_directory: PathBuf,
    /// 帶了但不再作用的舊選項,原樣放進 `Installed`。
    pub ignored_options: Vec<settings::IgnoredOption>,
}

/// 安裝前的計畫：照目前的設定安裝會是什麼樣子;唯讀，不改系統。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    /// 採用的設定。
    pub settings: settings::InstallSettings,
    /// 已經安裝過(重新安裝)。
    pub reinstall: bool,
}

/// 說明網頁的安裝參數總表。
pub const INSTALL_OPTIONS_URL: &str = "https://raychiutw.github.io/purrdr/host-service/#install-options";
/// 給 AI agent 看的純文字說明。
pub const LLMS_URL: &str = "https://raychiutw.github.io/purrdr/host-service/llms.txt";

/// 安裝完成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// 沒能完成、但不影響安裝結果的項目(例如指令別名沒加成、Tailscale serve 還指到舊埠)。
    pub warnings: Vec<String>,
    /// 產生配對碼的指令(安裝好的執行檔 `pair`)。
    pub pair_command: String,
    /// app 經 SSH 直接執行的主機服務執行檔(`bridge`、`ssh-pair`);路徑有空白時 None(不能不加引號呼叫)。
    pub bridge_executable: Option<String>,
    /// `bin/` 已加進使用者 PATH(`--no-path` 時 false)。
    pub added_to_path: bool,
    /// 這次安裝最後採用的設定與各自的來源。
    pub settings: settings::InstallSettings,
    /// 在 herdr 裡顯示配對 QR code 的快捷鍵;沒加(按鍵已被使用者占用)時是 None。
    pub herdr_shortcut: Option<String>,
    /// `bin/` 有指令別名 `purrdr`(raychiutw/purrdr.host#53)。
    pub command_alias: bool,
    /// 帶了但不再作用的舊選項(`--tailscale`、`--https-port` 等)。
    pub ignored_options: Vec<settings::IgnoredOption>,
}

impl Installed {
    /// 每一項最後採用的值與來源(沒辦法詢問時印出，讓使用者知道裝了什麼)。
    pub fn settings_summary(&self) -> String {
        self.settings.summary()
    }
}

impl std::fmt::Display for Installed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(formatter, "Installed. The host service starts at login.")?;
        let command = self.command();
        // 別名要等新終端機讀到 PATH 才打得到，沒加 PATH 時只給完整路徑。
        if self.short_name() {
            writeln!(formatter, "Next steps. Open a new terminal, then run:")?;
        } else {
            writeln!(formatter, "Next steps. On this computer run:")?;
        }
        writeln!(formatter, "  1. Relay (connect from anywhere):  {command} relay set")?;
        writeln!(formatter, "  2. Tailscale (HTTPS, optional):    {command} tailscale set")?;
        write!(formatter, "  3. Pair a device:  {command} pair")?;
        if self.short_name() {
            write!(formatter, "  (or run it now: {})", self.pair_command)?;
        }
        if let Some(shortcut) = &self.herdr_shortcut {
            write!(
                formatter,
                "\n  In herdr, press {shortcut} to show the QR code (restart herdr or run `herdr server reload-config` first)."
            )?;
        }
        for option in &self.ignored_options {
            write!(
                formatter,
                "\n{} was ignored: the install no longer touches Tailscale. Run: {command} {}",
                option.name, option.replacement
            )?;
        }
        self.write_change_later(formatter)
    }
}

impl Installed {
    /// 別名 `purrdr` 已加進 PATH,指令可以用短名稱。
    fn short_name(&self) -> bool {
        self.command_alias && self.added_to_path
    }

    /// 之後要打的指令:短名稱,否則是安裝好的執行檔完整路徑(複製貼上才打得到)。
    fn command(&self) -> String {
        if self.short_name() {
            command_alias::NAME.to_owned()
        } else {
            self.executable_command()
        }
    }

    /// 安裝好的執行檔(完整路徑,必要時加引號);不依賴 PATH,`--json` 給腳本用。
    pub(crate) fn executable_command(&self) -> String {
        self.pair_command.strip_suffix(" pair").unwrap_or(&self.pair_command).to_owned()
    }

    /// 加入 PATH 的提醒與之後怎麼改設定。
    fn write_change_later(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.added_to_path {
            let name = if self.command_alias { command_alias::NAME } else { "purrdr-host-service" };
            write!(formatter, "\nAdded to your PATH: open a new terminal to run {name} directly.")?;
        }
        let command = self.command();
        write!(
            formatter,
            "\n\nChange later:\n  Automatic updates:  {command} auto-update on|off\n  Other settings:     {command} install --<option> ...  (paired devices are kept)\n  All options:        {INSTALL_OPTIONS_URL}\n  For AI agents:      {LLMS_URL}"
        )?;
        Ok(())
    }
}

/// 重跑安裝的指令：`prefix` 加上這次的選項;不再作用的舊選項(`--tailscale`、`--https-port`)不帶。
/// session 名稱依執行的 shell 加引號(Windows 是 PowerShell,其他是 sh)。
pub fn rerun_install_command(prefix: &str, command: &InstallCommand, platform: InstallPlatform) -> String {
    let InstallCommand::Install {
        port,
        herdr_session,
        assume_yes,
        json,
        auto_update,
        add_to_path,
        ..
    } = command
    else {
        return prefix.to_owned();
    };
    let mut parts = vec![prefix.to_owned()];
    if let Some(port) = port {
        parts.push(format!("--port {port}"));
    }
    if let Some(session) = herdr_session {
        parts.push(format!("--session {}", shell_argument(session, platform)));
    }
    if *assume_yes {
        parts.push("--yes".to_owned());
    }
    match auto_update {
        Some(true) => parts.push("--auto-update".to_owned()),
        Some(false) => parts.push("--no-auto-update".to_owned()),
        None => {}
    }
    match add_to_path {
        Some(true) => parts.push("--path".to_owned()),
        Some(false) => parts.push("--no-path".to_owned()),
        None => {}
    }
    if *json {
        parts.push("--json".to_owned());
    }
    parts.join(" ")
}

/// 只有英數與 `._-` 時原樣，否則加單引號(sh 的 `'` 寫成 `'\''`,PowerShell 寫成 `''`)。
fn shell_argument(value: &str, platform: InstallPlatform) -> String {
    if !value.is_empty() && value.chars().all(|character| character.is_ascii_alphanumeric() || "._-".contains(character)) {
        return value.to_owned();
    }
    let escaped_quote = if platform == InstallPlatform::Windows { "''" } else { r"'\''" };
    format!("'{}'", value.replace('\'', escaped_quote))
}

/// 解除安裝完成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uninstalled {
    /// 沒能還原的項目。
    pub warnings: Vec<String>,
}

/// 安裝或解除安裝失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// 使用者在互動安裝裡取消。
    Declined,
    Autostart(String),
    NotInstalled,
    Io(String),
    /// 命令列參數不合法(`--json` 時也以 JSON 回報)。
    InvalidArguments(String),
    /// `PURRDR_*` 環境變數的值不合法。
    InvalidEnvironment(settings::SettingsError),
    /// 抓不到執行安裝需要的主機資訊(例如家目錄的環境變數沒設)。
    HostEnvironment(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.explain("purrdr-host-service install"))
    }
}

impl InstallError {
    /// 給使用者的說明：發生什麼、為什麼，最後一段 `Next:` 是下一步(`rerun` 是重跑安裝的完整指令)。
    pub fn explain(&self, rerun: &str) -> String {
        let then_rerun = format!("then run the install again:\n  {rerun}");
        match self {
            InstallError::Declined => "Install cancelled; nothing was changed.".to_owned(),
            InstallError::Autostart(message) => format!(
                "Could not set the host service to start at login: {message}\n\
                 Next: fix the problem above, {then_rerun}"
            ),
            InstallError::Io(message) => format!("{message}\nNext: fix the problem above, {then_rerun}"),
            InstallError::NotInstalled => "The Purrdr host service is not installed.".to_owned(),
            InstallError::InvalidArguments(message) => format!("{message}\nNext: see the install options with:\n  {rerun}"),
            InstallError::InvalidEnvironment(error) => error.explain(rerun),
            InstallError::HostEnvironment(message) => format!("{message}\nNext: run the install from a normal user session (with HOME or USERPROFILE set)."),
        }
    }

    /// 機器可讀的錯誤種類(`--json` 的 `error.kind`)。
    pub fn kind(&self) -> &'static str {
        match self {
            InstallError::Declined => "declined",
            InstallError::Autostart(_) => "autostart_failed",
            InstallError::NotInstalled => "not_installed",
            InstallError::Io(_) => "io_error",
            InstallError::InvalidArguments(_) => "invalid_arguments",
            InstallError::InvalidEnvironment(_) => "invalid_environment",
            InstallError::HostEnvironment(_) => "host_environment",
        }
    }

    fn io(error: std::io::Error) -> Self {
        InstallError::Io(error.to_string())
    }
}

/// 主機服務在家目錄裡的檔案位置。
pub(crate) struct ServiceLayout {
    platform: InstallPlatform,
    home: PathBuf,
    xdg_config_home: Option<PathBuf>,
}

impl ServiceLayout {
    pub(crate) fn of(environment: &HostEnvironment) -> Self {
        ServiceLayout {
            platform: environment.platform,
            home: environment.home.clone(),
            xdg_config_home: environment.xdg_config_home.clone(),
        }
    }

    pub(crate) fn directory(&self) -> PathBuf {
        crate::state_directory::default_state_directory(&self.home)
    }

    fn bin_directory(&self) -> PathBuf {
        self.directory().join("bin")
    }

    fn executable_name(&self) -> &'static str {
        match self.platform {
            InstallPlatform::Windows => "purrdr-host-service.exe",
            _ => "purrdr-host-service",
        }
    }

    fn executable(&self) -> PathBuf {
        self.bin_directory().join(self.executable_name())
    }

    /// Windows 自動啟動用的、不開 console 視窗的執行檔。
    fn background_executable_name(&self) -> &'static str {
        "purrdr-host-service-background.exe"
    }

    fn background_executable(&self) -> PathBuf {
        self.bin_directory().join(self.background_executable_name())
    }

    /// 要從下載資料夾複製到 `bin/` 的執行檔。
    fn executable_names(&self) -> Vec<&'static str> {
        match self.platform {
            InstallPlatform::Windows => vec![self.executable_name(), self.background_executable_name()],
            _ => vec![self.executable_name()],
        }
    }

    fn log_file(&self) -> PathBuf {
        self.directory().join("logs").join("host-service.log")
    }

    fn record_file(&self) -> PathBuf {
        self.directory().join("install.json")
    }
}

/// 安裝紀錄：解除安裝依它還原。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct InstallRecord {
    port: u16,
    herdr_session: Option<String>,
    /// 舊版安裝設的 `tailscale serve` 的 HTTPS 埠(0.2.0 的紀錄沒有這欄，當時固定 443);現在安裝不寫,只讀舊紀錄。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    https_port: Option<u16>,
    /// 舊版安裝寫入的 HTTPS 位址;現在安裝不寫。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    https_address: Option<String>,
    /// 舊版安裝是否設定了 `tailscale serve`;現在安裝不寫。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    serve_configured: Option<bool>,
    /// 安裝時新建的資料夾(相對家目錄),解除安裝時若是空的就刪除。
    created_directories: Vec<String>,
    /// 背景自動更新(0.5.0 以前的紀錄沒有這欄，視為開啟)。
    #[serde(default = "enabled")]
    auto_update: bool,
    /// 把 `bin/` 加進使用者 PATH(`--no-path` 關閉;0.6.0 以前的紀錄沒有這欄，視為開啟)。
    #[serde(default = "enabled")]
    add_to_path: bool,
    /// 安裝對 PATH 做的變更。
    #[serde(default)]
    path: user_path::PathChange,
    /// 安裝對 herdr config 加的快捷鍵(0.8.0 及以前的紀錄沒有這欄)。
    #[serde(default)]
    herdr_shortcut: herdr_shortcut::ShortcutChange,
    /// 舊版的 `--tailscale` 設定;現在安裝不寫，也不讀。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tailscale: Option<bool>,
    /// 更新頻道(0.22.0 以前的紀錄沒有這欄，視為 stable)。
    #[serde(default)]
    channel: crate::update::Channel,
}

impl InstallRecord {
    /// 舊版安裝設的 serve(沒設過時 None);紀錄沒有 HTTPS 位址時改用 `config.json` 的。
    fn legacy_serve(&self, state_directory: &Path) -> Option<tailscale::setup::TailscaleRecord> {
        if !self.serve_configured.unwrap_or(false) {
            return None;
        }
        let https_address = self
            .https_address
            .clone()
            .filter(|address| !address.is_empty())
            .or_else(|| service_config::https_address(state_directory).ok().flatten())
            .unwrap_or_default();
        Some(tailscale::setup::TailscaleRecord {
            https_port: self.https_port.unwrap_or(tailscale::DEFAULT_HTTPS_PORT),
            port: self.port,
            https_address,
        })
    }

    fn settings_snapshot(&self) -> settings::PreviousSettings {
        settings::PreviousSettings {
            port: self.port,
            herdr_session: self.herdr_session.clone(),
            auto_update: self.auto_update,
            add_to_path: self.add_to_path,
            channel: self.channel,
        }
    }
}

/// 主機橋接要執行的絕對路徑:app 不經 shell 引號直接呼叫，有空白就不能用;Windows 改用 8.3 短路徑。
fn bridge_executable(layout: &ServiceLayout, platform: InstallPlatform, system: &mut impl HostSystem) -> Option<String> {
    let has_no_whitespace = |path: &String| !path.chars().any(char::is_whitespace);
    let executable = layout.executable();
    let full_path = executable.to_string_lossy().into_owned();
    if has_no_whitespace(&full_path) {
        return Some(full_path);
    }
    if platform != InstallPlatform::Windows {
        return None;
    }
    system
        .short_path(&executable)
        .map(|short_path| short_path.to_string_lossy().into_owned())
        .filter(has_no_whitespace)
}

fn enabled() -> bool {
    true
}

/// `config.json` 裡安裝管的欄位(`bridge_executable`);其他欄位不動,檔案損毀就失敗。
fn write_service_config(state_directory: &Path, bridge_executable: Option<&str>) -> Result<(), InstallError> {
    service_config::update(state_directory, |config| {
        match bridge_executable {
            Some(executable) => config.insert("bridge_executable".to_owned(), serde_json::Value::String(executable.to_owned())),
            None => config.remove("bridge_executable"),
        };
    })
    .map_err(InstallError::Io)
}

/// 安裝與解除安裝主機服務。
pub struct Installer<S: HostSystem> {
    environment: HostEnvironment,
    system: S,
    /// 最近一次 `install` 已解析到的設定(安裝失敗時仍可讀，讓呼叫端說明各項設定與來源)。
    attempted: Option<settings::InstallSettings>,
    /// `status` 查 herdr 用的;None 依記錄的 session 與目前環境尋找(測試換掉)。
    herdr_cli: Option<HerdrCli>,
}

impl<S: HostSystem> Installer<S> {
    /// `status` 查 herdr 改用指定的執行方式。
    pub fn with_herdr_cli(mut self, cli: HerdrCli) -> Self {
        self.herdr_cli = Some(cli);
        self
    }

    pub fn new(environment: HostEnvironment, system: S) -> Self {
        Installer {
            environment,
            system,
            attempted: None,
            herdr_cli: None,
        }
    }

    /// 安裝用的系統(測試檢查假系統狀態)。
    pub fn system(&self) -> &S {
        &self.system
    }

    /// 安裝用的系統(測試調整假系統狀態)。
    pub fn system_mut(&mut self) -> &mut S {
        &mut self.system
    }

    /// 最近一次 `install` 已解析到的設定;還沒解析到(例如讀安裝紀錄就失敗)時 `None`。
    pub fn attempted_settings(&self) -> Option<&settings::InstallSettings> {
        self.attempted.as_ref()
    }

    /// 取回安裝用的系統(測試接著交給更新流程)。
    pub fn into_system(self) -> S {
        self.system
    }

    fn layout(&self) -> ServiceLayout {
        ServiceLayout::of(&self.environment)
    }

    /// 複製執行檔並設定登入後自動啟動;不碰 Tailscale(ADR-0035)。
    pub fn install(&mut self, options: &InstallOptions) -> Result<Installed, InstallError> {
        let layout = self.layout();
        let _lock = lock_record(&layout)?;
        let previous = self.read_record(&layout)?;
        let settings = settings::InstallSettings::from_options(&options.requested, previous.as_ref().map(InstallRecord::settings_snapshot));
        self.attempted = Some(settings.clone());
        // config.json 損毀就在動任何東西之前失敗。
        service_config::read(&layout.directory()).map_err(InstallError::Io)?;
        // 舊版安裝設的 serve 轉給 Tailscale 設定的紀錄,serve 與 HTTPS 位址不動。
        if let Some(legacy_serve) = previous.as_ref().and_then(|record| record.legacy_serve(&layout.directory())) {
            tailscale::setup::adopt_installer_serve(&layout.directory(), &legacy_serve).map_err(|error| InstallError::Io(error.to_string()))?;
        }

        let mut record = InstallRecord {
            port: settings.port.value,
            herdr_session: settings.herdr_session.value.clone(),
            https_port: None,
            https_address: None,
            serve_configured: None,
            created_directories: previous.as_ref().map(|record| record.created_directories.clone()).unwrap_or_default(),
            auto_update: settings.auto_update.value,
            add_to_path: settings.add_to_path.value,
            path: previous.as_ref().map(|record| record.path.clone()).unwrap_or_default(),
            herdr_shortcut: previous.as_ref().map(|record| record.herdr_shortcut.clone()).unwrap_or_default(),
            tailscale: None,
            channel: settings.channel.value,
        };
        if previous.is_some() {
            // 先停掉執行中的舊版，執行檔才換得掉(Windows)。
            autostart::unregister(&mut self.system, &layout, self.environment.user_name.as_deref())?;
        }
        let shortcut = match self.apply(&layout, options, &mut record) {
            Ok(shortcut) => shortcut,
            Err(error) => {
                // 重新安裝失敗時保留已配對的裝置，不還原。
                if previous.is_none() {
                    self.roll_back(&layout, &record);
                }
                return Err(error);
            }
        };
        let mut warnings = Vec::new();
        if autostart::stops_at_logout(&mut self.system, self.environment.platform) {
            warnings.push(
                "the host service stops when you log out of this computer and does not start until you log in again; run `loginctl enable-linger` to keep it running"
                    .to_owned(),
            );
        }
        let pair_command = format!("{} pair", shell_quoted(&layout.executable(), self.environment.platform));
        // 安裝不碰 Tailscale:serve 還指到舊本機埠時,提醒用 `tailscale set` 更新。
        if let Some(setup) = tailscale::setup::recorded_setup(&layout.directory())
            && setup.port != settings.port.value
        {
            warnings.push(format!(
                "tailscale serve HTTPS {} still forwards to local port {}: run `{} tailscale set` to point it at {}",
                setup.https_port,
                setup.port,
                pair_command.trim_end_matches(" pair"),
                settings.port.value
            ));
        }
        let bridge_executable = bridge_executable(&layout, self.environment.platform, &mut self.system);
        if bridge_executable.is_none() {
            warnings.push(format!("the SSH bridge is not available: {} contains spaces", layout.executable().display()));
        }
        let command_alias = match command_alias::ensure(&layout) {
            Ok(command_alias::CommandAlias::Created | command_alias::CommandAlias::Present) => true,
            Ok(command_alias::CommandAlias::Taken(file)) => {
                warnings.push(format!("the purrdr command was not added: {} already exists", file.display()));
                false
            }
            Err(error) => {
                warnings.push(format!("the purrdr command was not added: {error}"));
                false
            }
        };
        let herdr_shortcut = match shortcut {
            herdr_shortcut::Outcome::Added => Some(herdr_shortcut::KEY.to_owned()),
            herdr_shortcut::Outcome::Skipped(warning) => {
                warnings.push(warning);
                None
            }
        };
        Ok(Installed {
            warnings,
            pair_command,
            bridge_executable,
            added_to_path: record.add_to_path,
            settings,
            herdr_shortcut,
            command_alias,
            ignored_options: options.ignored_options.clone(),
        })
    }

    /// 照目前的設定安裝會是什麼樣子;唯讀。
    pub fn plan(&mut self, options: &InstallOptions) -> Result<InstallPlan, InstallError> {
        let layout = self.layout();
        let previous = self.read_record(&layout)?;
        let settings = settings::InstallSettings::from_options(&options.requested, previous.as_ref().map(InstallRecord::settings_snapshot));
        Ok(InstallPlan {
            settings,
            reinstall: previous.is_some(),
        })
    }

    fn read_record(&self, layout: &ServiceLayout) -> Result<Option<InstallRecord>, InstallError> {
        read_install_record(&layout.directory())
    }

    /// 安裝的每一步;`record` 隨時反映已做的變更，失敗時依它還原。
    fn apply(&mut self, layout: &ServiceLayout, options: &InstallOptions, record: &mut InstallRecord) -> Result<herdr_shortcut::Outcome, InstallError> {
        for directory in [layout.bin_directory(), layout.log_file().parent().unwrap().to_path_buf()] {
            self.create_directory(&directory, record)?;
        }
        for name in layout.executable_names() {
            let (source, destination) = (options.source_directory.join(name), layout.bin_directory().join(name));
            // 從安裝好的那份再執行 install 時，複製到自己會把檔案清空。
            if !same_file(&source, &destination) {
                copy_executable(&source, &destination).map_err(InstallError::io)?;
            }
        }
        write_service_config(
            &layout.directory(),
            bridge_executable(layout, self.environment.platform, &mut self.system).as_deref(),
        )?;

        if record.add_to_path {
            if let Some(profile) = user_path::shell_profile(layout, self.environment.shell.as_deref()) {
                let directory = profile
                    .parent()
                    .ok_or_else(|| InstallError::Io(format!("cannot find the folder of {}", profile.display())))?;
                self.create_directory(directory, record)?;
            }
            user_path::add(&mut self.system, layout, self.environment.shell.as_deref(), &mut record.path)?;
        } else {
            user_path::remove(&mut self.system, layout, &mut record.path)?;
        }

        if let Some(registration) = autostart::registration_file(layout) {
            self.create_directory(registration.parent().unwrap(), record)?;
        }
        for directory in autostart::system_created_directories(layout) {
            if !directory.exists() {
                self.record_created(&directory, record);
            }
        }
        let shortcut = self.add_herdr_shortcut(layout, record);
        write_json(&layout.record_file(), record)?;
        autostart::register(&mut self.system, layout, &service_arguments(record))?;
        Ok(shortcut)
    }

    /// herdr 快捷鍵是附加功能：寫不進 herdr config 時只給警告，不讓安裝失敗。
    fn add_herdr_shortcut(&self, layout: &ServiceLayout, record: &mut InstallRecord) -> herdr_shortcut::Outcome {
        let file = herdr_shortcut::config_file(&self.environment);
        let added = file
            .parent()
            .map_or(Ok(()), |directory| self.create_directory(directory, record))
            .and_then(|()| herdr_shortcut::add(&file, &layout.executable(), self.environment.platform, &mut record.herdr_shortcut));
        added.unwrap_or_else(|error| herdr_shortcut::Outcome::Skipped(format!("the herdr shortcut for pairing was not added to {}: {error}", file.display())))
    }

    /// 安裝失敗時盡力還原;還原本身的錯誤不蓋過原本的錯誤。
    fn roll_back(&mut self, layout: &ServiceLayout, record: &InstallRecord) {
        let _ = autostart::unregister(&mut self.system, layout, self.environment.user_name.as_deref());
        let _ = user_path::remove(&mut self.system, layout, &mut record.path.clone());
        let _ = herdr_shortcut::remove(&mut record.herdr_shortcut.clone());
        let _ = self.remove_files(layout, record);
    }

    /// `auto-update on|off`:改安裝紀錄的 `auto_update`。
    pub fn set_auto_update(&mut self, enabled: bool) -> Result<(), InstallError> {
        self.change_record(|record| record.auto_update = enabled)
    }

    /// `update --channel`:改安裝紀錄的更新頻道(不下載、不降版)。
    pub fn set_channel(&mut self, channel: crate::update::Channel) -> Result<(), InstallError> {
        self.change_record(|record| record.channel = channel)
    }

    fn change_record(&self, change: impl FnOnce(&mut InstallRecord)) -> Result<(), InstallError> {
        let layout = self.layout();
        let _lock = lock_record(&layout)?.ok_or(InstallError::NotInstalled)?;
        let mut record = self.read_record(&layout)?.ok_or(InstallError::NotInstalled)?;
        change(&mut record);
        write_json(&layout.record_file(), &record)
    }

    /// 主機服務、自動啟動、`tailscale serve` 與 herdr 的狀態。
    pub async fn status(&mut self, socket_environment: &SocketEnvironment) -> HostStatus {
        self.status_with_probe(socket_environment, is_listening).await
    }

    /// 同 `status`,但「埠有沒有人在聽」由呼叫端提供的探測決定(測試注入假探測,不依賴真實埠狀態)。
    #[doc(hidden)]
    pub async fn status_with_probe<F, Fut>(&mut self, socket_environment: &SocketEnvironment, probe: F) -> HostStatus
    where
        F: FnOnce(u16) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let layout = self.layout();
        let record = self.read_record(&layout).ok().flatten();
        let port = record.as_ref().map_or(crate::DEFAULT_PORT, |record| record.port);
        let tailscale_setup = tailscale::setup::recorded_setup(&layout.directory());
        let https_port = tailscale_setup.as_ref().map_or(tailscale::DEFAULT_HTTPS_PORT, |setup| setup.https_port);
        // 沒有 Tailscale 設定就不查,也不呼叫 `tailscale`(ADR-0035)。
        let serve = if tailscale_setup.is_some() {
            Some(match Tailscale::locate(&mut self.system, self.environment.platform) {
                Ok(tailscale) => tailscale.serve_status(&mut self.system, https_port, port),
                Err(error) => ServeStatus::Unavailable(error.to_string()),
            })
        } else {
            None
        };
        let session = record.as_ref().and_then(|record| record.herdr_session.clone());
        let listening = probe(port).await;
        let autostart_registered = autostart::is_registered(&mut self.system, &layout);
        let auto_update_setting = record.as_ref().map(|record| record.auto_update);
        let channel_setting = record.as_ref().map(|record| record.channel);
        HostStatus {
            installed: record.is_some(),
            autostart_registered,
            auto_restart: autostart_registered.then(|| autostart::auto_restart_note(&layout)).flatten(),
            listening,
            port,
            https_port,
            https_address: tailscale_setup.map(|setup| setup.https_address).filter(|address| !address.is_empty()),
            serve,
            herdr: herdr_status(
                self.environment.platform,
                session.as_deref(),
                self.herdr_cli.clone().unwrap_or_else(|| HerdrCli::search(session.as_deref())),
                socket_environment,
            )
            .await,
            auto_update: auto_update_setting,
            channel: channel_setting,
            log_directory: layout.directory().join("logs"),
            vanished_run: if listening {
                None
            } else {
                crate::shutdown::vanished_previous_run(&layout.directory(), std::process::id(), &crate::shutdown::SystemProcesses)
            },
        }
    }

    /// 移除自動啟動、Tailscale 設定記錄的 serve 與主機服務的檔案;還原不了的項目列在 `warnings`。
    pub fn uninstall(&mut self) -> Result<Uninstalled, InstallError> {
        let layout = self.layout();
        let mut record = self.read_record(&layout)?.ok_or(InstallError::NotInstalled)?;
        let mut warnings = Vec::new();

        autostart::unregister(&mut self.system, &layout, self.environment.user_name.as_deref())?;
        user_path::remove(&mut self.system, &layout, &mut record.path)?;
        herdr_shortcut::remove(&mut record.herdr_shortcut)?;
        if let Err(error) = tailscale::setup::remove_recorded_serve(&mut self.system, self.environment.platform, &layout.directory()) {
            warnings.push(format!("tailscale serve was not removed: {error}"));
        }
        // 包裝指向即將刪除的執行檔，先還原 Antigravity 的 status line(raychiutw/purrdr.host#142)。
        if let Err(failure) = crate::antigravity_usage::AntigravityUsage::new(Some(self.environment.home.clone())).restore() {
            warnings.push(format!("the Antigravity status line was not restored: {failure:?}"));
        }
        // hook 指向即將刪除的執行檔(raychiutw/purrdr.host#128)。
        if let Err(failure) =
            crate::claude_hooks::ClaudeHooks::for_uninstall(self.environment.home.clone(), self.environment.claude_config_directory.clone()).restore()
        {
            warnings.push(format!("the Claude hooks were not restored: {failure:?}"));
        }
        // Antigravity 的手機核准 hook 也指向這個執行檔(raychiutw/purrdr.host#207)。
        if let Err(failure) = crate::antigravity_hooks::AntigravityHooks::new(Some(self.environment.home.clone())).restore() {
            warnings.push(format!("the Antigravity hook was not restored: {failure:?}"));
        }
        // 主題參考檔(raychiutw/purrdr.host#155)。
        if let Err(failure) = crate::herdr_theme::ThemeReference::for_home(self.environment.home.clone()).restore() {
            warnings.push(format!("the theme reference was not removed: {failure:?}"));
        }
        // Codex 啟動器(raychiutw/purrdr.host#147)。
        if let Err(failure) = crate::codex_launcher::CodexLauncher::for_home(self.environment.home.clone()).restore() {
            warnings.push(format!("the Codex launcher was not removed: {failure:?}"));
        }
        // Codex 的終端機標題(raychiutw/purrdr.host#171)。
        let agent_files = crate::transcript::TranscriptEnvironment {
            home: Some(self.environment.home.clone()),
            codex_home: self.environment.codex_home.clone(),
            ..Default::default()
        };
        if let Err(failure) = crate::codex_title_setting::CodexTitleSetting::new(&agent_files).restore_recorded() {
            warnings.push(format!("the Codex terminal title was not restored: {failure:?}"));
        }
        warnings.extend(self.restore_through_herdr(record.herdr_session.as_deref()));
        if let Ok(Some(pairing)) = crate::orca::PairingStore::new(&layout.directory()).load() {
            warnings.push(format!(
                "the Orca pairing was removed from this computer, but Orca still accepts it: {}",
                crate::orca::command::revoke_hint(&pairing)
            ));
        }
        self.remove_files(&layout, &record)?;
        Ok(Uninstalled { warnings })
    }

    /// 要由 herdr 還原的:Agent 整合與推播外掛。只動安裝紀錄裡有的,沒有紀錄就不執行 herdr。回沒能還原的說明。
    fn restore_through_herdr(&self, session: Option<&str>) -> Vec<String> {
        let home = Some(self.environment.home.clone());
        let herdr = self.herdr_cli.clone().unwrap_or_else(|| HerdrCli::search(session));
        let integration = crate::agent_integration::AgentIntegration::new(herdr.clone(), home.clone());
        let plugin = crate::push_plugin::PushPlugin::new(herdr, home);
        // 呼叫端已經在 tokio 裡,不能在同一個執行緒上再等一次。
        let restored = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                    Ok::<_, std::io::Error>(runtime.block_on(async {
                        let mut warnings: Vec<String> = integration
                            .restore_recorded()
                            .await
                            .into_iter()
                            .map(|failure| format!("a herdr agent integration was not removed: {failure:?}"))
                            .collect();
                        if let Err(failure) = plugin.remove_recorded().await {
                            warnings.push(format!("the push plugin was not removed from herdr: {failure}"));
                        }
                        warnings
                    }))
                })
                .join()
        });
        match restored {
            Ok(Ok(warnings)) => warnings,
            Ok(Err(error)) => vec![format!("the herdr agent integrations and the push plugin were not removed: {error}")],
            Err(_) => vec!["the herdr agent integrations and the push plugin were not removed".to_owned()],
        }
    }

    /// 刪除主機服務的資料夾，再刪除安裝時新建、現在是空的資料夾(由深到淺)。
    fn remove_files(&mut self, layout: &ServiceLayout, record: &InstallRecord) -> Result<(), InstallError> {
        let created: Vec<PathBuf> = record
            .created_directories
            .iter()
            .rev()
            .map(|relative| self.environment.home.join(relative))
            .filter(|directory| !directory.starts_with(layout.directory()))
            .collect();
        let running_from_installed_copy = self.environment.current_executable.starts_with(layout.directory());
        if self.environment.platform == InstallPlatform::Windows && running_from_installed_copy {
            return self.system.remove_directory_after_exit(&layout.directory(), &created).map_err(InstallError::io);
        }
        // taskkill 剛結束的背景程式，Windows 可能還沒放開執行檔，稍等重試。
        let mut attempts_left = 10;
        loop {
            match std::fs::remove_dir_all(layout.directory()) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) if attempts_left > 0 => {
                    attempts_left -= 1;
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
                Err(error) => return Err(InstallError::io(error)),
                Ok(()) => break,
            }
        }
        for directory in created {
            let _ = std::fs::remove_dir(directory);
        }
        Ok(())
    }

    /// 建立資料夾，並把新建的每一層記在安裝紀錄。
    fn create_directory(&self, directory: &Path, record: &mut InstallRecord) -> Result<(), InstallError> {
        let mut missing: Vec<&Path> = directory.ancestors().take_while(|ancestor| !ancestor.exists()).collect();
        std::fs::create_dir_all(directory).map_err(InstallError::io)?;
        missing.reverse();
        for created in missing {
            self.record_created(created, record);
        }
        Ok(())
    }

    fn record_created(&self, directory: &Path, record: &mut InstallRecord) {
        if let Ok(relative) = directory.strip_prefix(&self.environment.home) {
            record.created_directories.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// 安裝紀錄裡的本機埠;沒有安裝(或讀不到)時 None。
pub(crate) fn installed_port(state_directory: &Path) -> Option<u16> {
    read_install_record(state_directory).ok().flatten().map(|record| record.port)
}

/// 舊版安裝設的 serve;沒設過(或讀不到紀錄)時 None。
pub(crate) fn installed_serve(state_directory: &Path) -> Option<tailscale::setup::TailscaleRecord> {
    read_install_record(state_directory).ok().flatten()?.legacy_serve(state_directory)
}

/// 讀安裝紀錄;沒有安裝時回 None。
fn read_install_record(state_directory: &Path) -> Result<Option<InstallRecord>, InstallError> {
    let path = state_directory.join("install.json");
    let text = match std::fs::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.map_err(InstallError::io)?,
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| InstallError::Io(format!("{}: {error}", path.display())))
}

async fn is_listening(port: u16) -> bool {
    let connect = tokio::net::TcpStream::connect(("127.0.0.1", port));
    matches!(tokio::time::timeout(std::time::Duration::from_secs(2), connect).await, Ok(Ok(_)))
}

async fn herdr_status(platform: InstallPlatform, session: Option<&str>, cli: HerdrCli, socket_environment: &SocketEnvironment) -> HerdrStatus {
    let socket_platform = if platform == InstallPlatform::Windows {
        Platform::Windows
    } else {
        Platform::Unix
    };
    let socket = match HerdrSocket::resolve(socket_platform, session, socket_environment) {
        Ok(socket) => socket,
        Err(error) => return HerdrStatus::NotRunning(format!("cannot resolve herdr socket: {error:?}")),
    };
    let herdr = HerdrClient::new(socket);
    let failure = match herdr.request("ping", serde_json::json!({})).await {
        Ok(pong) => {
            return HerdrStatus::Running {
                version: pong["version"].as_str().unwrap_or("unknown").to_owned(),
            };
        }
        Err(failure) => format!("{failure:?}"),
    };
    match crate::herdr_setup::readiness(&herdr, &cli).await {
        crate::protocol::HerdrReadiness::NotInstalled => HerdrStatus::NotInstalled,
        crate::protocol::HerdrReadiness::NotRunning => HerdrStatus::NotRunning(failure),
        _ => HerdrStatus::Unknown(failure),
    }
}

/// 自動啟動時傳給主機服務的參數。
fn service_arguments(record: &InstallRecord) -> Vec<String> {
    let mut arguments = vec!["--port".to_owned(), record.port.to_string()];
    if let Some(session) = &record.herdr_session {
        arguments.extend(["--session".to_owned(), session.clone()]);
    }
    arguments
}

/// 終端機可以直接貼上執行的路徑(有空白時加引號;PowerShell 要 `&` 才會執行引號內的路徑)。
pub(crate) fn shell_quoted(path: &Path, platform: InstallPlatform) -> String {
    let text = path.display().to_string();
    match (text.contains(' '), platform) {
        (false, _) => text,
        (true, InstallPlatform::Windows) => format!("& \"{text}\""),
        (true, _) => format!("\"{text}\""),
    }
}

/// 複製執行檔;Windows 目的檔正在執行(例如 agy 的 status line)時改名後再複製。
fn copy_executable(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        replace_executable::copy_replacing(source, destination, &|from, to| std::fs::copy(from, to))
    }
    #[cfg(not(windows))]
    {
        std::fs::copy(source, destination).map(|_| ())
    }
}

fn same_file(first: &Path, second: &Path) -> bool {
    match (first.canonicalize(), second.canonicalize()) {
        (Ok(first), Ok(second)) => first == second,
        _ => false,
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), InstallError> {
    let text = serde_json::to_string_pretty(value).expect("可序列化");
    crate::atomic_file::write_atomically(path, text.as_bytes()).map_err(InstallError::io)
}

struct RecordLock(std::fs::File);

impl Drop for RecordLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lock_record(layout: &ServiceLayout) -> Result<Option<RecordLock>, InstallError> {
    let opened = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(layout.directory().join("install.lock"));
    let file = match opened {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.map_err(InstallError::io)?,
    };
    file.lock().map_err(InstallError::io)?;
    Ok(Some(RecordLock(file)))
}

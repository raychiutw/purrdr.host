use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::protocol::{AdePairingCommands, AdeState};
use crate::version_command::{self, Outcome};

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// 這台主機上有沒有安裝 Orca,以及它的版本。只看檔案在不在、只執行它的指令問版本:不啟動 Orca,也不讀它的資料。
#[derive(Debug, Clone, Default)]
pub struct OrcaInstallation {
    commands: Vec<PathBuf>,
    /// 只能證明有安裝,問不到版本。
    shortcuts: Vec<PathBuf>,
    /// 都找不到時能不能說沒有安裝。
    is_exhaustive: bool,
    /// 使用者在這個系統上打的指令名稱;不認得的系統是空的。
    name: Option<&'static str>,
}

impl OrcaInstallation {
    pub fn on_this_host() -> Self {
        Self::at(std::env::consts::OS, Path::new("/"), |name| std::env::var(name).ok())
    }

    /// 位置來自 Orca 自己的安裝檔(1.4.324)。Windows 可以裝在任何資料夾,所以也看安裝檔建立的開始功能表捷徑;
    /// Linux 的 AppImage 放在哪裡都行,找不到不代表沒有。
    /// 名稱要分得出別的 Orca:Plotly 的也叫 `orca.app`,Linux 的 `orca` 是 GNOME 的螢幕報讀器。
    pub fn at(os: &str, root: &Path, variable: impl Fn(&str) -> Option<String>) -> Self {
        const MAC_COMMAND: &str = "Applications/Orca.app/Contents/Resources/bin/orca";
        const START_MENU: &str = "Microsoft/Windows/Start Menu/Programs/Orca.lnk";
        let under = |name: &str, file: &str| {
            variable(name)
                .filter(|directory| !directory.is_empty())
                .map(|directory| Path::new(&directory).join(file))
        };
        let (commands, shortcuts) = match os {
            "macos" => (vec![Some(root.join(MAC_COMMAND)), under("HOME", MAC_COMMAND)], vec![]),
            "windows" => (
                vec![under("LOCALAPPDATA", "Programs/orca/resources/bin/orca.exe")],
                vec![under("APPDATA", START_MENU), under("PROGRAMDATA", START_MENU)],
            ),
            _ => (vec![Some(root.join("usr/bin/orca-ide")), under("HOME", ".local/bin/orca-ide")], vec![]),
        };
        OrcaInstallation {
            commands: commands.into_iter().flatten().collect(),
            shortcuts: shortcuts.into_iter().flatten().collect(),
            is_exhaustive: matches!(os, "macos" | "windows"),
            name: match os {
                "macos" | "windows" => Some("orca"),
                "linux" => Some("orca-ide"),
                _ => None,
            },
        }
    }

    pub fn pairing_commands(&self) -> Option<AdePairingCommands> {
        self.name.map(|name| AdePairingCommands {
            create_link: format!("{name} pair --mobile --address 127.0.0.1"),
            connect: "purrdr orca connect".to_owned(),
        })
    }

    /// 每次都重新看,裝好或移除之後不必重啟主機服務。
    pub fn state(&self) -> AdeState {
        if self.commands.iter().chain(&self.shortcuts).any(|file| file.exists()) {
            AdeState::NotPaired
        } else if self.is_exhaustive {
            AdeState::NotInstalled
        } else {
            AdeState::Unknown
        }
    }

    /// 每次都重新問:Linux 的 AppImage 更新後,指令檔本身不會變。
    pub async fn version(&self) -> Option<String> {
        let command = self.commands.iter().find(|file| file.exists())?;
        match version_command::run(command, VERSION_TIMEOUT, |_| {}).await {
            Outcome::Exited(status, output) if status.success() => version_command::version_in(&output),
            _ => None,
        }
    }
}

use std::path::{Path, PathBuf};

use crate::herdr_socket::Platform;

/// 判斷主機上有沒有安裝 Orca 的位置。只看檔案在不在:不啟動 Orca,也不讀它的資料。
#[derive(Debug, Clone, Default)]
pub struct OrcaInstallation {
    markers: Vec<PathBuf>,
}

impl OrcaInstallation {
    pub fn on_this_host(platform: Platform) -> Self {
        Self::at(platform, Path::new("/"), |name| std::env::var(name).ok())
    }

    /// 位置來自 Orca 自己的安裝檔(1.4.324)。Windows 可以裝在任何資料夾,所以也看安裝檔建立的開始功能表捷徑。
    /// 名稱要分得出別的 Orca:Plotly 的也叫 `orca.app`,Linux 的 `orca` 是 GNOME 的螢幕報讀器。
    pub fn at(platform: Platform, root: &Path, variable: impl Fn(&str) -> Option<String>) -> Self {
        const MAC_APP: &str = "Applications/Orca.app/Contents/Resources/bin/orca";
        const START_MENU: &str = "Microsoft/Windows/Start Menu/Programs/Orca.lnk";
        let under = |name: &str, file: &str| {
            variable(name)
                .filter(|directory| !directory.is_empty())
                .map(|directory| Path::new(&directory).join(file))
        };
        let markers = match platform {
            Platform::Unix => vec![
                Some(root.join(MAC_APP)),
                under("HOME", MAC_APP),
                Some(root.join("usr/bin/orca-ide")),
                under("HOME", ".local/bin/orca-ide"),
            ],
            Platform::Windows => vec![
                under("LOCALAPPDATA", "Programs/orca/resources/bin/orca.exe"),
                under("APPDATA", START_MENU),
                under("PROGRAMDATA", START_MENU),
            ],
        };
        OrcaInstallation {
            markers: markers.into_iter().flatten().collect(),
        }
    }

    /// 每次都重新看,裝好或移除之後不必重啟主機服務。
    pub fn is_present(&self) -> bool {
        self.markers.iter().any(|marker| marker.exists())
    }
}

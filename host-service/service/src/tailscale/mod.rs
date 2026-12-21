//! Tailscale:前置條件檢查、`tailscale serve` 設定、埠占用判斷,以及 `purrdr tailscale set|off|status`(ADR-0035)。
//!
//! 檢查與 serve 設定原本在安裝流程裡,搬到這裡讓安裝與 Tailscale 設定共用。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::install::InstallPlatform;
use crate::install::system::HostSystem;

pub mod command;
mod error;
pub mod setup;

pub use error::TailscaleError;

/// `tailscale serve` 預設的 HTTPS 埠。
pub const DEFAULT_HTTPS_PORT: u16 = 443;

/// 建議 HTTPS 埠時依序檢查的候選埠。`tailscale serve --https` 可用任何埠
/// (https://tailscale.com/kb/1242/tailscale-serve),這裡挑 Funnel 也允許的 443、8443、10000
/// (https://tailscale.com/kb/1223/funnel),再加 9443、10443,多個服務並存時仍找得到空埠。
pub const CANDIDATE_HTTPS_PORTS: [u16; 5] = [443, 8443, 9443, 10_000, 10_443];

/// 找到的 tailscale CLI。
pub struct Tailscale {
    program: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    self_node: Option<SelfNode>,
    current_tailnet: Option<CurrentTailnet>,
    cert_domains: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SelfNode {
    #[serde(rename = "DNSName")]
    dns_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CurrentTailnet {
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: bool,
}

impl Tailscale {
    /// 依序試 PATH 上的 `tailscale` 與各平台的預設安裝位置。
    pub fn locate(system: &mut impl HostSystem, platform: InstallPlatform) -> Result<Tailscale, TailscaleError> {
        let candidates: &[&str] = match platform {
            InstallPlatform::MacOs => &["tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"],
            InstallPlatform::Linux => &["tailscale"],
            InstallPlatform::Windows => &["tailscale", r"C:\Program Files\Tailscale\tailscale.exe"],
        };
        candidates
            .iter()
            .find(|program| system.run(program, &["version".into()]).is_ok_and(|output| output.success))
            .map(|program| Tailscale { program: (*program).into() })
            .ok_or(TailscaleError::Missing)
    }

    /// 確認已連上 tailnet、MagicDNS 與 HTTPS Certificates 已啟用，回傳這台主機的 FQDN。
    pub fn host_name(&self, system: &mut impl HostSystem) -> Result<String, TailscaleError> {
        let output = self.run(system, &["status", "--json"])?;
        let status: Status = serde_json::from_str(&output).map_err(|error| TailscaleError::Failed(format!("unexpected tailscale status: {error}")))?;
        if status.backend_state != "Running" {
            return Err(TailscaleError::NotRunning(status.backend_state));
        }
        if !status.current_tailnet.is_some_and(|tailnet| tailnet.magic_dns_enabled) {
            return Err(TailscaleError::MagicDnsDisabled);
        }
        if status.cert_domains.unwrap_or_default().is_empty() {
            return Err(TailscaleError::HttpsCertificatesDisabled);
        }
        let host_name = status.self_node.map(|node| node.dns_name.trim_end_matches('.').to_owned()).unwrap_or_default();
        if host_name.is_empty() {
            return Err(TailscaleError::Failed("tailscale status has no DNS name for this machine".into()));
        }
        Ok(host_name)
    }

    /// 把 HTTPS `https_port` 轉到主機服務。
    pub fn serve(&self, system: &mut impl HostSystem, https_port: u16, port: u16) -> Result<(), TailscaleError> {
        let arguments = vec!["serve".into(), "--bg".into(), format!("--https={https_port}"), serve_target(port)];
        let succeeded = system
            .run_attached(&self.program, &arguments)
            .map_err(|error| TailscaleError::Failed(error.to_string()))?;
        if succeeded { Ok(()) } else { Err(TailscaleError::ServeFailed { https_port }) }
    }

    /// HTTPS `https_port` 目前的 proxy 設定(路徑 → 目標);沒有設定時是空的。
    pub fn https_handlers(&self, system: &mut impl HostSystem, https_port: u16) -> Result<BTreeMap<String, String>, TailscaleError> {
        let output = self.run(system, &["serve", "status", "--json"])?;
        let output = output.trim();
        let config: ServeConfig = if output.is_empty() {
            ServeConfig::default()
        } else {
            serde_json::from_str(output).map_err(|_| TailscaleError::Failed(format!("unexpected tailscale serve status: {output}")))?
        };
        let suffix = format!(":{https_port}");
        Ok(config
            .web
            .unwrap_or_default()
            .into_iter()
            .filter(|(host_port, _)| host_port.ends_with(&suffix))
            .flat_map(|(_, web)| web.handlers.unwrap_or_default())
            .map(|(path, handler)| (path, handler.proxy.unwrap_or_else(|| "(not a proxy)".into())))
            .collect())
    }

    /// 移除 HTTPS `https_port` 的設定，但只在它仍是安裝時設的那一個時才移除。
    pub fn remove_serve(&self, system: &mut impl HostSystem, https_port: u16, port: u16) -> Result<(), TailscaleError> {
        let handlers = self.https_handlers(system, https_port)?;
        if handlers.is_empty() {
            return Ok(());
        }
        if handlers != BTreeMap::from([("/".to_owned(), serve_target(port))]) {
            return Err(TailscaleError::ServeChanged {
                https_port,
                handlers: describe(&handlers),
            });
        }
        self.run(system, &["serve", &format!("--https={https_port}"), "off"]).map(|_| ())
    }

    fn run(&self, system: &mut impl HostSystem, arguments: &[&str]) -> Result<String, TailscaleError> {
        let arguments: Vec<String> = arguments.iter().map(|argument| (*argument).to_owned()).collect();
        let output = system
            .run(&self.program, &arguments)
            .map_err(|error| TailscaleError::Failed(error.to_string()))?;
        if !output.success {
            return Err(TailscaleError::Failed(format!(
                "tailscale {} failed: {}",
                arguments.join(" "),
                output.stderr.trim()
            )));
        }
        Ok(output.stdout)
    }
}

/// `tailscale serve status --json` 裡用得到的部分。
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ServeConfig {
    web: Option<BTreeMap<String, WebServer>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WebServer {
    handlers: Option<BTreeMap<String, Handler>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Handler {
    proxy: Option<String>,
}

/// 例如 `/ → http://127.0.0.1:3000`。
pub fn describe(handlers: &BTreeMap<String, String>) -> String {
    handlers
        .iter()
        .map(|(path, target)| format!("{path} -> {target}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 主機服務的 HTTPS 位址;443 不寫埠。
pub fn https_address(host_name: &str, https_port: u16) -> String {
    if https_port == DEFAULT_HTTPS_PORT {
        format!("https://{host_name}")
    } else {
        format!("https://{host_name}:{https_port}")
    }
}

/// `tailscale serve` 的 proxy 目標(官方文件：proxy 只支援 `http://127.0.0.1`)。
pub fn serve_target(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// `tailscale serve` 在主機服務 HTTPS 埠上的設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeStatus {
    /// 轉到主機服務(proxy 目標)。
    Configured(String),
    NotConfigured,
    /// 轉到別的地方。
    Other(String),
    /// 查不到(例如 Tailscale 沒裝)。
    Unavailable(String),
}

/// 建議 HTTPS 埠時跳過的候選埠，與占用它的服務(`tailscale serve` 的 `路徑 -> 目標`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedHttpsPort {
    pub port: u16,
    pub handlers: String,
}

/// 被跳過的候選埠與占用者,例如 `443 is used by / -> http://127.0.0.1:8765; 8443 is used by …`。
pub fn describe_skipped(skipped: &[SkippedHttpsPort]) -> String {
    skipped
        .iter()
        .map(|skipped| format!("{} is used by {}", skipped.port, skipped.handlers))
        .collect::<Vec<_>>()
        .join("; ")
}

/// HTTPS 埠的建議值：`port` 是第一個可用的候選埠(沒有時 `None`),`skipped` 是它前面被別人占用的候選埠。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsPortSuggestion {
    pub port: Option<u16>,
    pub skipped: Vec<SkippedHttpsPort>,
}

/// 先前由 Purrdr 設的 serve(HTTPS 埠與當時的本機埠)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnServe {
    pub https_port: u16,
    pub port: u16,
}

/// 一個 HTTPS 埠的使用狀況。
pub enum PortUse {
    Free,
    /// 已轉到主機服務;`in_place` 表示目標就是這次要用的本機埠。
    Ours {
        in_place: bool,
    },
    Taken(String),
}

impl Tailscale {
    /// HTTPS 埠目前是空的、已是主機服務的，還是被別的服務占用(本機埠 `port`;`own` 是先前自己設的 serve)。
    pub fn check_https_port(&self, system: &mut impl HostSystem, https_port: u16, port: u16, own: Option<OwnServe>) -> Result<PortUse, TailscaleError> {
        let handlers = self.https_handlers(system, https_port)?;
        let proxy_to = |port: u16| BTreeMap::from([("/".to_owned(), serve_target(port))]);
        if handlers.is_empty() {
            return Ok(PortUse::Free);
        }
        if handlers == proxy_to(port) {
            return Ok(PortUse::Ours { in_place: true });
        }
        if own.is_some_and(|own| own.https_port == https_port && handlers == proxy_to(own.port)) {
            return Ok(PortUse::Ours { in_place: false });
        }
        Ok(PortUse::Taken(describe(&handlers)))
    }

    /// 沒指定 HTTPS 埠時的建議值(本機埠 `port`);唯讀，不改系統。
    pub fn suggest_https_port(&self, system: &mut impl HostSystem, port: u16, own: Option<OwnServe>) -> Result<HttpsPortSuggestion, TailscaleError> {
        // 上次的埠仍是自己的就不換。
        if let Some(own) = own
            && matches!(self.check_https_port(system, own.https_port, port, Some(own))?, PortUse::Ours { .. })
        {
            return Ok(HttpsPortSuggestion {
                port: Some(own.https_port),
                skipped: Vec::new(),
            });
        }
        let mut skipped = Vec::new();
        for candidate in CANDIDATE_HTTPS_PORTS {
            match self.check_https_port(system, candidate, port, own)? {
                PortUse::Taken(handlers) => skipped.push(SkippedHttpsPort { port: candidate, handlers }),
                PortUse::Free | PortUse::Ours { .. } => {
                    return Ok(HttpsPortSuggestion {
                        port: Some(candidate),
                        skipped,
                    });
                }
            }
        }
        Ok(HttpsPortSuggestion { port: None, skipped })
    }

    /// HTTPS `https_port` 目前的 serve 狀態(本機埠 `port`)。
    pub fn serve_status(&self, system: &mut impl HostSystem, https_port: u16, port: u16) -> ServeStatus {
        let target = serve_target(port);
        match self.https_handlers(system, https_port) {
            Ok(handlers) if handlers.is_empty() => ServeStatus::NotConfigured,
            Ok(handlers) if handlers == BTreeMap::from([("/".to_owned(), target.clone())]) => ServeStatus::Configured(target),
            Ok(handlers) => ServeStatus::Other(describe(&handlers)),
            Err(error) => ServeStatus::Unavailable(error.to_string()),
        }
    }
}

/// 設定 `tailscale serve` 前給使用者看的說明。
pub fn certificate_transparency_notice(host_name: &str) -> String {
    format!(
        "Tailscale will get an HTTPS certificate for {host_name}. Certificates are recorded in public Certificate Transparency logs, \
         so this name becomes publicly visible. If it reveals something sensitive, rename this machine at \
         https://login.tailscale.com/admin/machines first."
    )
}

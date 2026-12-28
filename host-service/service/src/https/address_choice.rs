//! `purrdr https set` 沒寫位址時,列出這台電腦在區網的名稱與 IP 讓使用者選(ADR-0044)。

use std::net::{IpAddr, Ipv6Addr};

use crate::prompter::Prompter;

/// 一個網路介面上的一個 IP。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterface {
    pub name: String,
    pub ip: IpAddr,
    /// VPN 通道這類點對點介面,區網上的裝置連不到。
    pub is_point_to_point: bool,
}

/// 這台電腦在區網的樣子。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalNetwork {
    /// 區網上的裝置解析得到的名稱;沒有就是 None。
    pub computer_name: Option<String>,
    pub interfaces: Vec<NetworkInterface>,
}

impl LocalNetwork {
    /// 讀這台電腦目前的名稱與使用中的介面;讀不到的就不列。
    pub fn detect() -> LocalNetwork {
        let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
        LocalNetwork {
            computer_name: raw_computer_name().as_deref().and_then(mdns_name),
            interfaces: interfaces
                .into_iter()
                .filter(|interface| interface.is_oper_up())
                .map(|interface| NetworkInterface {
                    ip: interface.ip(),
                    is_point_to_point: interface.is_p2p(),
                    name: interface.name,
                })
                .collect(),
        }
    }

    /// 可以給區網裝置連的 IP:私有網段的 IPv4;一個都沒有時才列私有的 IPv6。
    fn reachable(&self) -> Vec<&NetworkInterface> {
        let mut found: Vec<&NetworkInterface> = Vec::new();
        for interface in &self.interfaces {
            let is_listed = found.iter().any(|listed| listed.ip == interface.ip);
            if !is_listed && !interface.is_point_to_point && !is_virtual(&interface.name) && is_private(interface.ip) {
                found.push(interface);
            }
        }
        if found.iter().any(|interface| interface.ip.is_ipv4()) {
            found.retain(|interface| interface.ip.is_ipv4());
        }
        found
    }
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.is_unique_local() && !is_tailscale(ip),
    }
}

/// Tailscale 的 IPv6 都在 fd7a:115c:a1e0::/48。
fn is_tailscale(ip: Ipv6Addr) -> bool {
    ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0]
}

/// 容器與虛擬機的內部網路。Hyper-V 的外部交換器(`vEthernet (<自訂名稱>)`)接在真的區網上,不算。
fn is_virtual(name: &str) -> bool {
    const PREFIXES: [&str; 18] = [
        "docker",
        "br-",
        "bridge10",
        "veth",
        "virbr",
        "vmnet",
        "vmenet",
        "vboxnet",
        "lxcbr",
        "lxdbr",
        "podman",
        "cni",
        "flannel",
        "vethernet (wsl",
        "vethernet (default switch",
        "vethernet (nat",
        "vmware network adapter",
        "virtualbox host-only",
    ];
    let name = name.to_ascii_lowercase();
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// 主機名稱的第一段加上 `.local`(mDNS);不能當位址的名稱回 None。
fn mdns_name(raw: &str) -> Option<String> {
    let label = raw.trim().split('.').next()?;
    let is_usable = super::is_host_name(label) && !label.eq_ignore_ascii_case("localhost");
    is_usable.then(|| format!("{label}.local"))
}

/// macOS 的 Bonjour 名稱。
#[cfg(target_os = "macos")]
fn raw_computer_name() -> Option<String> {
    output_of("/usr/sbin/scutil", &["--get", "LocalHostName"])
}

/// Windows 10 起以完整的主機名稱回應 mDNS;環境變數 `COMPUTERNAME` 最多只有 15 個字元。
#[cfg(windows)]
fn raw_computer_name() -> Option<String> {
    let root = std::env::var("SystemRoot").ok()?;
    output_of(&format!(r"{root}\System32\hostname.exe"), &[])
}

/// Linux 要有 Avahi 在執行,區網上的裝置才解析得到 `.local` 名稱。
#[cfg(not(any(target_os = "macos", windows)))]
fn raw_computer_name() -> Option<String> {
    if !std::path::Path::new("/run/avahi-daemon/pid").exists() {
        return None;
    }
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
}

/// 固定的程式與參數,經安裝指令共用的 [`HostSystem`] 執行。
#[cfg(any(target_os = "macos", windows))]
fn output_of(program: &str, arguments: &[&str]) -> Option<String> {
    use crate::install::system::{HostSystem, ProcessHostSystem};

    let arguments: Vec<String> = arguments.iter().map(|&argument| argument.to_owned()).collect();
    let output = ProcessHostSystem.run(program, &arguments).ok()?;
    output.success.then_some(output.stdout)
}

/// 列出名稱與 IP(都帶 `listen_port`)讓使用者選或自己輸入;沒有可列的就直接請使用者輸入。
/// 取消、沒輸入或輸入結束時回 None。
pub(crate) fn choose_address(network: &LocalNetwork, listen_port: u16, prompter: &mut impl Prompter) -> Option<String> {
    let mut addresses = Vec::new();
    let mut items = Vec::new();
    if let Some(name) = &network.computer_name {
        let address = format!("{}:{listen_port}", name.to_ascii_lowercase());
        items.push(format!("{address}  (this computer's name; keeps working when its IP changes)"));
        addresses.push(address);
    }
    for interface in network.reachable() {
        let address = std::net::SocketAddr::new(interface.ip, listen_port).to_string();
        items.push(format!("{address}  ({})", interface.name));
        addresses.push(address);
    }
    if addresses.is_empty() {
        prompter.say("No name or private IP address of this computer was found.");
        return type_address(listen_port, prompter);
    }
    prompter.say("Which address should your devices use to reach this computer?");
    let another = items.len();
    items.push("Enter another address".to_owned());
    items.push("Cancel".to_owned());
    let chosen = prompter.choose(&items, 0)?;
    if chosen == another {
        return type_address(listen_port, prompter);
    }
    addresses.into_iter().nth(chosen)
}

fn type_address(listen_port: u16, prompter: &mut impl Prompter) -> Option<String> {
    let prompt = format!("Address, for example host.example.com:{listen_port} (press Enter to cancel): ");
    loop {
        let answer = prompter.read_line(&prompt)?;
        if answer.trim().is_empty() {
            return None;
        }
        match super::parse_address(&answer) {
            Ok(address) => return Some(address.text),
            Err(reason) => prompter.say(&reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_name_becomes_the_name_other_devices_resolve() {
        assert_eq!(mdns_name("Study-Mac\n").as_deref(), Some("Study-Mac.local"));
        assert_eq!(mdns_name("DESKTOP-1\r\n").as_deref(), Some("DESKTOP-1.local"));
        assert_eq!(mdns_name("host.example.com\n").as_deref(), Some("host.local"));
        for unusable in ["", "\n", "MY_PC", "書房", "localhost"] {
            assert_eq!(mdns_name(unusable), None, "{unusable:?}");
        }
    }

    #[test]
    fn detection_reads_the_interfaces_of_this_computer() {
        let network = LocalNetwork::detect();

        assert!(network.interfaces.iter().any(|interface| interface.ip.is_loopback()));
    }
}

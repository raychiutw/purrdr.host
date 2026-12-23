//! 連線傳輸(#318):這條 app 連線是從哪個入口進來的,記進稽核與日誌,也讓 `devices.list` 回報目前連著的傳輸。
//!
//! 主機服務只有兩個入口:中繼,以及 127.0.0.1 的 WebSocket。後者再分兩種:`tailscale serve` 代理進來的 HTTPS,
//! 以及 SSH 登入後由 `purrdr-host-service bridge` 接進來的橋接(purrdr.ios#ADR-0018)。兩者在主機看來都是本機連線,
//! 所以橋接在第一個請求的標頭帶上 `X-Purrdr-Bridge: <權杖>`,權杖是主機服務資料夾裡只有本人可讀的 `bridge-token`;
//! 對得上才算 SSH,其餘一律算 HTTPS。tailnet 上的裝置讀不到這個檔案,冒不了橋接。

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use subtle::ConstantTimeEq;

/// 橋接在第一個 HTTP 請求加的標頭(小寫,HTTP 標頭不分大小寫)。
pub const BRIDGE_HEADER: &str = "x-purrdr-bridge";
/// 主機服務資料夾裡放橋接權杖的檔案。
pub const BRIDGE_TOKEN_FILE: &str = "bridge-token";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConnectionTransport {
    /// 經 `tailscale serve` 代理的 HTTPS(以及其他不是橋接、不是中繼的本機連線)。
    Https,
    /// SSH 登入後經主機橋接。
    Ssh,
    /// 經中繼服務。
    Relay,
}

impl ConnectionTransport {
    /// 稽核、日誌與協定用的固定字串。
    pub fn as_str(self) -> &'static str {
        match self {
            ConnectionTransport::Https => "https",
            ConnectionTransport::Ssh => "ssh",
            ConnectionTransport::Relay => "relay",
        }
    }

    pub fn parse(text: &str) -> Option<ConnectionTransport> {
        [ConnectionTransport::Https, ConnectionTransport::Ssh, ConnectionTransport::Relay]
            .into_iter()
            .find(|transport| transport.as_str() == text)
    }

    pub fn of_local_pairing(presented: Option<&str>, bridge_token: Option<&str>, forwarded_proto: Option<&str>) -> Option<ConnectionTransport> {
        if Self::of_local_request(presented, bridge_token) == ConnectionTransport::Ssh {
            return Some(ConnectionTransport::Ssh);
        }
        let original_proto = forwarded_proto?.split(',').next()?.trim();
        original_proto.eq_ignore_ascii_case("https").then_some(ConnectionTransport::Https)
    }

    /// 本機 WebSocket 升級請求的傳輸:標頭帶對橋接權杖是 SSH,否則是 HTTPS。
    pub fn of_local_request(presented: Option<&str>, bridge_token: Option<&str>) -> ConnectionTransport {
        match (presented, bridge_token) {
            (Some(presented), Some(expected)) if bool::from(presented.as_bytes().ct_eq(expected.as_bytes())) => ConnectionTransport::Ssh,
            _ => ConnectionTransport::Https,
        }
    }
}

/// 讀(或第一次產生)橋接權杖。
pub fn load_or_create_bridge_token(state_directory: &Path) -> io::Result<String> {
    crate::hook_events::load_or_create_named_token(state_directory, BRIDGE_TOKEN_FILE)
}

/// 讀橋接權杖(橋接端用;沒有就是主機服務還沒產生,橋接照常運作、只是不標記)。
pub fn read_bridge_token(state_directory: &Path) -> Option<String> {
    let saved = std::fs::read_to_string(state_directory.join(BRIDGE_TOKEN_FILE)).ok()?;
    let token = saved.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// 目前連著的 app 連線,依裝置分(全主機共用)。同一支裝置可以同時有多條,各自可能走不同傳輸。
#[derive(Clone, Default)]
pub struct LiveConnections {
    by_device: Arc<Mutex<HashMap<String, Vec<ConnectionTransport>>>>,
}

impl LiveConnections {
    /// 登記一條連線;回傳的守衛 drop 時登出(連線怎麼結束都一樣)。
    pub fn register(&self, device_id: &str, transport: ConnectionTransport) -> LiveConnection {
        self.lock().entry(device_id.to_owned()).or_default().push(transport);
        LiveConnection {
            live: self.clone(),
            device_id: device_id.to_owned(),
            transport,
        }
    }

    /// 這支裝置目前連著的傳輸(去重、固定順序);沒有連線時是空的。
    pub fn transports_of(&self, device_id: &str) -> Vec<ConnectionTransport> {
        let mut transports = self.lock().get(device_id).cloned().unwrap_or_default();
        transports.sort();
        transports.dedup();
        transports
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<ConnectionTransport>>> {
        self.by_device.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 一條已登記的連線;drop 時登出。
pub struct LiveConnection {
    live: LiveConnections,
    device_id: String,
    transport: ConnectionTransport,
}

impl Drop for LiveConnection {
    fn drop(&mut self) {
        let mut by_device = self.live.lock();
        if let Some(transports) = by_device.get_mut(&self.device_id) {
            if let Some(position) = transports.iter().position(|transport| *transport == self.transport) {
                transports.swap_remove(position);
            }
            if transports.is_empty() {
                by_device.remove(&self.device_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_bridge_token_makes_a_local_request_ssh() {
        let of = ConnectionTransport::of_local_request;
        assert_eq!(of(Some("secret"), Some("secret")), ConnectionTransport::Ssh);
        assert_eq!(of(Some("guess"), Some("secret")), ConnectionTransport::Https);
        assert_eq!(of(None, Some("secret")), ConnectionTransport::Https);
        // 主機服務沒有權杖(存不了):任何標頭都不算橋接。
        assert_eq!(of(Some("secret"), None), ConnectionTransport::Https);
    }

    #[test]
    fn live_connections_track_each_transport_and_forget_when_the_guard_drops() {
        let live = LiveConnections::default();
        assert!(live.transports_of("d").is_empty());
        let first = live.register("d", ConnectionTransport::Relay);
        let second = live.register("d", ConnectionTransport::Relay);
        let third = live.register("d", ConnectionTransport::Https);
        assert_eq!(live.transports_of("d"), [ConnectionTransport::Https, ConnectionTransport::Relay]);
        drop(first);
        assert_eq!(
            live.transports_of("d"),
            [ConnectionTransport::Https, ConnectionTransport::Relay],
            "還有一條中繼"
        );
        drop(second);
        assert_eq!(live.transports_of("d"), [ConnectionTransport::Https]);
        drop(third);
        assert!(live.transports_of("d").is_empty());
        assert!(live.transports_of("other").is_empty());
    }
}

//! 中繼配對設定(raychiutw/purrdr.host#219、#331):存在主機服務資料夾的 `relay-pairing.json`，只有本人可讀。
//! 主機上以 `purrdr relay set` 貼上設定碼(ADR-0032);`relay.install`(要帶 `relay_url`)與 `relay.remove` 是寫入類，唯讀裝置被拒。
//! 金鑰只存在這個檔案，不進 log、稽核或任何回覆(只回雜湊)。

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PAIRING_FILE: &str = "relay-pairing.json";
const MAX_URL_LENGTH: usize = 2048;

/// 中繼配對金鑰:64 位小寫 hex。建立時就驗證,所以拿到手的一定合格;JSON 與檔案格式仍是一般字串(serde transparent)。
/// `Debug` 不印內容(金鑰不能有機會進 log);`Display` 印完整金鑰,只給要把金鑰交給後台的地方用。
#[derive(Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct RelayKey(String);

impl RelayKey {
    /// 驗證格式;不合格回原因(不含內容,因為內容就是金鑰)。
    pub fn parse(text: &str) -> Result<RelayKey, &'static str> {
        if is_key(text) {
            Ok(RelayKey(text.to_owned()))
        } else {
            Err("relay key must be 64 lowercase hex digits")
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RelayKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::fmt::Debug for RelayKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RelayKey(..)")
    }
}

impl std::str::FromStr for RelayKey {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        RelayKey::parse(text)
    }
}

impl<'de> Deserialize<'de> for RelayKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        RelayKey::parse(&text).map_err(|_| serde::de::Error::custom("invalid relay key"))
    }
}

/// 一份中繼配對設定:主機中繼金鑰(64 位小寫 hex)與中繼服務網址(ADR-0032;由設定碼取得)。舊檔多出來的欄位讀取時靜默略過。
/// 與「純中繼配對」(新裝置經中繼完成配對,ADR-0030)是兩回事。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    /// 主機中繼金鑰;連線時的憑證,雜湊就是房間 id。
    pub key: RelayKey,
    /// 中繼服務網址:`https://<網域>[:<埠>]`,不帶路徑。
    pub relay_url: String,
}

// 手寫 Debug:金鑰不能有機會進 log。
impl std::fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Pairing").finish_non_exhaustive()
    }
}

impl Pairing {
    /// 格式檢查:網址要是合格的 `https://<網域>[:<埠>]`(金鑰的格式在 `RelayKey::parse`)。回不合格的原因(不含內容)。
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_relay_url(&self.relay_url) {
            return Err("relay url must be https://<domain>[:<port>] without a path");
        }
        Ok(())
    }

    /// 金鑰的雜湊(32 bytes 的 SHA-256，小寫 hex),也是房間 id;app 與 QR 用它指到這台主機的房間。
    pub fn key_hash(&self) -> Option<String> {
        crate::push_plugin::key_hash(self.key.as_str())
    }
}

fn is_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 中繼服務網址格式:`https://<網域>`(可帶埠號),不帶路徑、query、fragment、帳密或空白。
pub(crate) fn is_relay_url(url: &str) -> bool {
    let Some(authority) = url.strip_prefix("https://") else { return false };
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    url.len() <= MAX_URL_LENGTH
        && host.split('.').all(is_dns_label)
        && port.is_none_or(|port| port.len() <= 5 && port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port != 0))
}

/// DNS 標籤:1 到 63 個英數字或連字號,不以連字號開頭或結尾。
fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// 資料夾裡的配對檔。
#[derive(Debug, Clone)]
pub struct PairingStore {
    path: PathBuf,
}

impl PairingStore {
    pub fn new(state_directory: &Path) -> Self {
        PairingStore {
            path: state_directory.join(PAIRING_FILE),
        }
    }

    /// 讀目前的配對;沒有檔案或是舊格式(有 `ticket_endpoint`、沒有網址)是 `Ok(None)`。檔案壞掉或內容不合格回 `Err`(呼叫端當成沒有配對、不連，並記 log)。
    pub fn load(&self) -> io::Result<Option<Pairing>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let invalid = || io::Error::other("relay pairing file is malformed");
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| invalid())?;
        if is_legacy(&value) {
            return Ok(None);
        }
        let pairing: Pairing = serde_json::from_value(value).map_err(|_| invalid())?;
        pairing.validate().map_err(|_| invalid())?;
        Ok(Some(pairing))
    }

    /// 檔案是舊格式(後台發憑證時代:有 `ticket_endpoint`、沒有 `relay_url`),要用設定碼重新設定。
    pub fn is_legacy(&self) -> bool {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|value| is_legacy(&value))
    }

    /// 寫入(覆寫)配對;只有本人可讀。
    pub fn save(&self, pairing: &Pairing) -> io::Result<()> {
        let bytes = serde_json::to_vec(pairing).expect("配對可序列化");
        crate::atomic_file::write_atomically_with_mode(&self.path, &bytes, Some(0o600))
    }

    /// 移除配對;回原本有沒有。
    pub fn remove(&self) -> io::Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

fn is_legacy(value: &serde_json::Value) -> bool {
    value.get("relay_url").is_none() && value.get("ticket_endpoint").is_some()
}

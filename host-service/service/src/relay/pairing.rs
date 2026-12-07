//! 中繼配對金鑰的設定(raychiutw/purrdr.host#219):存在主機服務資料夾的 `relay-pairing.json`，只有本人可讀。
//! 操作比照推播配對:app 以 `relay.install`／`relay.remove` 設定與移除(寫入類，唯讀裝置被拒)，主機上以 `purrdr relay` 指令。
//! 金鑰只存在這個檔案，不進 log、稽核或任何回覆(只回雜湊)。

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PAIRING_FILE: &str = "relay-pairing.json";
const MAX_ENDPOINT_LENGTH: usize = 2048;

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

/// 一份中繼配對設定(程式內的 `Pairing`):中繼配對金鑰(64 位小寫 hex)加後台發憑證的網址、中繼服務的網址。
/// 與「純中繼配對」(新裝置經中繼完成配對,ADR-0030)是兩回事。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    /// 配對金鑰;只用來向後台領憑證。
    pub key: RelayKey,
    /// 後台 `POST /v1/relay/host-ticket` 的完整網址(https)。
    pub ticket_endpoint: String,
    /// 中繼服務的 WebSocket 網址(wss)。
    pub relay_endpoint: String,
}

// 手寫 Debug:金鑰不能有機會進 log。
impl std::fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Pairing").finish_non_exhaustive()
    }
}

impl Pairing {
    /// 格式檢查:兩個網址(金鑰的格式在 `RelayKey::parse`)要是 https／wss、不含空白與控制字元。回不合格的原因(不含內容)。
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_url(&self.ticket_endpoint, "https://") {
            return Err("relay ticket endpoint must be an https URL");
        }
        if !is_url(&self.relay_endpoint, "wss://") {
            return Err("relay endpoint must be a wss URL");
        }
        Ok(())
    }

    /// 金鑰的雜湊(32 bytes 的 SHA-256，小寫 hex),與後台 `relay_pairings.key_hash` 同算法;app 用它對後台註冊與撤銷。
    pub fn key_hash(&self) -> Option<String> {
        crate::push_plugin::key_hash(self.key.as_str())
    }
}

fn is_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_url(url: &str, scheme: &str) -> bool {
    url.len() > scheme.len()
        && url.len() <= MAX_ENDPOINT_LENGTH
        && url.starts_with(scheme)
        && !url.chars().any(|character| character.is_whitespace() || character.is_control())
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

    /// 讀目前的配對;沒有檔案是 `Ok(None)`。檔案壞掉或內容不合格回 `Err`(呼叫端當成沒有配對、不連，並記 log)。
    pub fn load(&self) -> io::Result<Option<Pairing>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let invalid = || io::Error::other("relay pairing file is malformed");
        let pairing: Pairing = serde_json::from_str(&text).map_err(|_| invalid())?;
        pairing.validate().map_err(|_| invalid())?;
        Ok(Some(pairing))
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

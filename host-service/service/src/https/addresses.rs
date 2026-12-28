//! 主機的 HTTPS 位址清單(ADR-0044):有順序,每一項記位址與由誰提供。
//!
//! 清單存在 `config.json` 的 `https_addresses`,第一個同時寫進舊版讀的 `https_address`。
//! 自己做的 TLS 與 `--public-ca` 另有 `https.json`、Tailscale 另有 `tailscale.json`;舊版只改得到那些檔案,
//! 所以讀的時候以它們核對,對不上的以舊版寫的為準。

use std::path::Path;

use purrdr_relay_wire::https_pairing::canonical_address;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{HttpsMode, HttpsRecord};
use crate::install::service_config;

const HTTPS_ADDRESSES: &str = "https_addresses";

/// HTTPS 位址由誰提供 TLS。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressProvider {
    /// 主機服務自己的 TLS 監聽(`purrdr https set`),app 釘選指紋。
    Listener,
    /// 使用者自己的反向代理與公共 CA(`purrdr https set --public-ca`)。
    PublicCa,
    /// Tailscale Serve(`purrdr tailscale set`)。
    Tailscale,
    /// 不是由這些指令設定的(例如直接改 `config.json`);照公共 CA 使用。
    #[serde(other)]
    Other,
}

/// 清單裡的一個位址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedAddress {
    /// `https://主機[:埠]`。
    pub address: String,
    pub provider: AddressProvider,
    /// app 要釘選的 TLS 指紋;走系統 CA 的位址沒有。
    pub tls_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub address: String,
    pub provider: AddressProvider,
}

impl Entry {
    /// 由 `purrdr https set` 加的。
    pub(crate) fn is_own(&self) -> bool {
        matches!(self.provider, AddressProvider::Listener | AddressProvider::PublicCa)
    }
}

/// 兩個位址指到同一個地方(大小寫、寫不寫埠 443 都算同一個)。
fn is_same(one: &str, other: &str) -> bool {
    one == other || canonical_address(one).is_some_and(|canonical| canonical_address(other) == Some(canonical))
}

/// 改清單用的內容;改完要 `save`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AddressList(Vec<Entry>);

impl AddressList {
    /// 要改設定時用:`config.json` 損毀是錯誤,不覆蓋。
    pub(crate) fn load(state_directory: &Path) -> Result<AddressList, String> {
        Self::from_config(state_directory, &service_config::read(state_directory)?)
    }

    /// 只讀時用:`config.json` 讀不出來就只看其他設定檔。
    pub(crate) fn load_readable(state_directory: &Path) -> Result<AddressList, String> {
        Self::from_config(state_directory, &service_config::read(state_directory).unwrap_or_default())
    }

    fn from_config(state_directory: &Path, config: &Map<String, Value>) -> Result<AddressList, String> {
        let first = config.get(service_config::HTTPS_ADDRESS).and_then(Value::as_str);
        let own = HttpsRecord::load(state_directory)?;
        let tailscale = crate::tailscale::setup::current_record(state_directory).map_err(|error| error.to_string())?;
        let saved = config
            .get(HTTPS_ADDRESSES)
            .and_then(|saved| serde_json::from_value::<Vec<Entry>>(saved.clone()).ok());
        if let Some(mut entries) = saved {
            entries.retain(|entry| match entry.provider {
                AddressProvider::Listener => own.as_ref().is_some_and(|record| record.listen_port().is_some()),
                AddressProvider::PublicCa => own.is_some(),
                AddressProvider::Tailscale => tailscale.is_some(),
                AddressProvider::Other => true,
            });
            if entries.first().map(|entry| entry.address.as_str()) == first {
                return Ok(AddressList(entries));
            }
        }
        Ok(Self::from_single_address(
            first,
            own.as_ref(),
            tailscale.as_ref().map(|record| record.https_address.as_str()),
        ))
    }

    /// 舊版只有一個位址:`config.json` 的那一個,加上還開著的 TLS 監聽。
    fn from_single_address(first: Option<&str>, own: Option<&HttpsRecord>, tailscale: Option<&str>) -> AddressList {
        let mut list = AddressList(Vec::new());
        if let Some(first) = first {
            let provider = match own {
                Some(record) if is_same(&record.https_address, first) => match record.mode {
                    HttpsMode::Listener { .. } => AddressProvider::Listener,
                    HttpsMode::PublicCa => AddressProvider::PublicCa,
                },
                _ if tailscale.is_some_and(|address| is_same(address, first)) => AddressProvider::Tailscale,
                _ => AddressProvider::Other,
            };
            list.set(first, provider);
        }
        if let Some(record) = own.filter(|record| record.listen_port().is_some()) {
            list.set(&record.https_address, AddressProvider::Listener);
        }
        list
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.0
    }

    pub(crate) fn find(&self, address: &str) -> Option<&Entry> {
        self.0.iter().find(|entry| is_same(&entry.address, address))
    }

    pub(crate) fn first_from(&self, provider: AddressProvider) -> Option<&Entry> {
        self.0.iter().find(|entry| entry.provider == provider)
    }

    /// 加到最後;已經有同一個位址就原地更新。
    pub(crate) fn set(&mut self, address: &str, provider: AddressProvider) {
        self.replace(address, provider, |entry| is_same(&entry.address, address));
    }

    /// Tailscale 只有一個位址:換主機名稱或埠時原地更新。
    pub(crate) fn set_tailscale(&mut self, address: &str) {
        self.replace(address, AddressProvider::Tailscale, |entry| {
            entry.provider == AddressProvider::Tailscale || is_same(&entry.address, address)
        });
    }

    fn replace(&mut self, address: &str, provider: AddressProvider, replaced: impl Fn(&Entry) -> bool) {
        let position = self.0.iter().position(&replaced).unwrap_or(self.0.len());
        self.0.retain(|entry| !replaced(entry));
        self.0.insert(
            position,
            Entry {
                address: address.to_owned(),
                provider,
            },
        );
    }

    /// 移除符合條件的項目,回傳它們的位址。
    pub(crate) fn remove(&mut self, removed: impl Fn(&Entry) -> bool) -> Vec<String> {
        let addresses = self.0.iter().filter(|entry| removed(entry)).map(|entry| entry.address.clone()).collect();
        self.0.retain(|entry| !removed(entry));
        addresses
    }

    /// 寫回 `config.json`,其他欄位不動。
    pub(crate) fn save(&self, state_directory: &Path) -> Result<(), String> {
        service_config::update(state_directory, |config| match self.0.first() {
            Some(first) => {
                config.insert(service_config::HTTPS_ADDRESS.to_owned(), Value::String(first.address.clone()));
                config.insert(HTTPS_ADDRESSES.to_owned(), serde_json::to_value(&self.0).expect("可序列化"));
            }
            None => {
                config.remove(service_config::HTTPS_ADDRESS);
                config.remove(HTTPS_ADDRESSES);
            }
        })
    }
}

/// 主機目前的 HTTPS 位址,依順序;`purrdr pair` 沒指定位址時用第一個。
pub fn addresses(state_directory: &Path) -> Result<Vec<PublishedAddress>, String> {
    let list = AddressList::load_readable(state_directory)?;
    let fingerprint = match list.first_from(AddressProvider::Listener) {
        Some(_) => super::tls_fingerprint(state_directory)?,
        None => None,
    };
    let published = |entry: Entry| PublishedAddress {
        tls_fingerprint: fingerprint.clone().filter(|_| entry.provider == AddressProvider::Listener),
        address: entry.address,
        provider: entry.provider,
    };
    Ok(list.0.into_iter().map(published).collect())
}

/// 清單的第一個位址(`purrdr pair` 預設用它)。
pub(crate) fn first_address(state_directory: &Path) -> Result<Option<String>, String> {
    Ok(AddressList::load_readable(state_directory)?
        .entries()
        .first()
        .map(|entry| entry.address.clone()))
}

/// 配對這個位址要執行的指令:清單的第一個不必寫 `--address`。
pub(crate) fn pair_command(state_directory: &Path, address: &str) -> String {
    let is_first = first_address(state_directory).is_ok_and(|first| first.as_deref() == Some(address));
    if is_first {
        "purrdr pair".to_owned()
    } else {
        format!("purrdr pair --address {address}")
    }
}

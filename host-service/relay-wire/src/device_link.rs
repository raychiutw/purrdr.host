//! 帶全部連線方式的配對連結(ADR-0044):`purrdr pair` 給電腦的那一行,以及接收端的解析。
//!
//! 第一個 HTTPS 位址與中繼用 [`pair_link_with_tls`] 原本的欄位,其他位址放在 `aa`,既有的解析會忽略它。
//! `aa` 是逗號分隔的清單,每一項是省略 `https://` 的位址;要釘選公鑰的位址在後面接 `~` 與指紋(同 `tf` 的格式)。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::https_pairing::canonical_address;
use crate::pairing_wire::{RelayInvitation, TLS_FINGERPRINT_PARAMETER, link_pairing_code, link_values, pair_link_with_tls, parse_pair_link, query_value};

const MORE_ADDRESSES_PARAMETER: &str = "aa";
const SCHEME: &str = "https://";

/// 連結上的一個 HTTPS 位址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkAddress {
    /// `https://主機[:埠]`。
    pub address: String,
    /// 有值就只認這把 TLS 公鑰(SPKI 的 SHA-256),沒有就走系統 CA;可直接給 [`crate::https_pairing::AddressBinding::new`]。
    pub tls_fingerprint: Option<[u8; 32]>,
}

impl LinkAddress {
    /// `tls_fingerprint` 是 `tf` 的格式(43 字元 base64url);位址或指紋不合規回 `None`。
    pub fn new(address: &str, tls_fingerprint: Option<&str>) -> Option<LinkAddress> {
        canonical_address(address)?;
        Some(LinkAddress {
            address: address.to_owned(),
            tls_fingerprint: match tls_fingerprint {
                Some(text) => Some(URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()?),
                None => None,
            },
        })
    }

    fn fingerprint_text(&self) -> Option<String> {
        self.tls_fingerprint.map(|fingerprint| URL_SAFE_NO_PAD.encode(fingerprint))
    }

    fn list_item(&self) -> String {
        let authority = self.address.get(SCHEME.len()..).unwrap_or_default();
        match self.fingerprint_text() {
            Some(fingerprint) => format!("{authority}~{fingerprint}"),
            None => authority.to_owned(),
        }
    }

    fn from_list_item(item: &str) -> Option<LinkAddress> {
        let (authority, fingerprint) = match item.split_once('~') {
            Some((authority, fingerprint)) => (authority, Some(fingerprint)),
            None => (item, None),
        };
        LinkAddress::new(&format!("{SCHEME}{authority}"), fingerprint)
    }
}

/// 配對連結的全部內容;手機的連結也讀得懂。`Debug` 不印配對碼。
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceInvitation {
    pub pairing_code: String,
    /// 依主機的順序;只有中繼時是空的。
    pub addresses: Vec<LinkAddress>,
    pub relay: Option<RelayInvitation>,
}

impl std::fmt::Debug for DeviceInvitation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceInvitation")
            .field("addresses", &self.addresses)
            .field("relay", &self.relay)
            .finish_non_exhaustive()
    }
}

/// 帶全部連線方式的配對連結;`relay` 同 [`crate::pairing_wire::pair_link`]。
pub fn device_link(url_scheme: &str, addresses: &[LinkAddress], code: &str, relay: Option<(&str, &str, &str, &str)>) -> String {
    let first = addresses.first();
    let link = pair_link_with_tls(
        url_scheme,
        first.map_or("", |first| &first.address),
        code,
        relay,
        first.and_then(LinkAddress::fingerprint_text).as_deref(),
    );
    let more: Vec<String> = addresses.iter().skip(1).map(LinkAddress::list_item).collect();
    if more.is_empty() {
        link
    } else {
        format!("{link}&{MORE_ADDRESSES_PARAMETER}={}", query_value(&more.join(",")))
    }
}

/// 解析配對連結;不是配對連結、不完整、沒有任何連線方式,或有一個位址、指紋不合規都回 `None`(不改走系統 CA)。
/// 不認得的欄位忽略;中繼欄位不完整時只當沒有中繼。
pub fn parse_device_link(text: &str) -> Option<DeviceInvitation> {
    let values = link_values(text)?;
    let value = |name: &str| values.get(name).map(String::as_str);
    let mut addresses = Vec::new();
    if let Some(address) = value("address").filter(|address| !address.is_empty()) {
        addresses.push(LinkAddress::new(address, value(TLS_FINGERPRINT_PARAMETER))?);
    }
    if let Some(more) = value(MORE_ADDRESSES_PARAMETER) {
        for item in more.split(',') {
            addresses.push(LinkAddress::from_list_item(item)?);
        }
    }
    let relay = parse_pair_link(text);
    if addresses.is_empty() && relay.is_none() {
        return None;
    }
    Some(DeviceInvitation {
        pairing_code: link_pairing_code(&values)?.to_owned(),
        addresses,
        relay,
    })
}

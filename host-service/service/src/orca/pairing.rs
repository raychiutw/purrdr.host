use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::secure_channel::decode_key;

pub const PAIRING_FILE: &str = "orca-pairing.json";
const LINK_PREFIXES: [&str; 2] = ["orca://pair?code=", "orca://pair/?code="];
const OFFER_VERSION: u64 = 2;
const MAX_TOKEN_LENGTH: usize = 512;
const MAX_DEVICE_ID_LENGTH: usize = 128;
const DECODER: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    NotALink,
    Damaged,
    NewerVersion,
    NotMobile,
    NotThisComputer,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            LinkError::NotALink => "not an Orca pairing link; run `orca pair --mobile --address 127.0.0.1` and paste the whole orca:// link",
            LinkError::Damaged => "the Orca pairing link is damaged; copy the whole orca:// link again",
            LinkError::NewerVersion => "this Orca pairing link has a version this host service does not know; update the host service",
            LinkError::NotMobile => {
                "this link is not a mobile pairing and would give more access than needed; run `orca pair --mobile --address 127.0.0.1` and paste that link"
            }
            LinkError::NotThisComputer => {
                "this link points to another address; only an Orca on this computer can be connected. Run `orca pair --mobile --address 127.0.0.1` and paste that link"
            }
        })
    }
}

impl std::error::Error for LinkError {}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceToken(String);

impl DeviceToken {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for DeviceToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DeviceToken(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    pub address: SocketAddr,
    pub orca_public_key: String,
    pub device_token: DeviceToken,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Offer {
    endpoint: String,
    device_token: DeviceToken,
    #[serde(rename = "publicKeyB64")]
    public_key: String,
    paired_device_id: Option<String>,
    scope: Option<String>,
}

impl Pairing {
    pub fn from_link(text: &str) -> Result<Pairing, LinkError> {
        let text = text.trim();
        let code = LINK_PREFIXES.iter().find_map(|prefix| text.strip_prefix(prefix)).ok_or(LinkError::NotALink)?;
        let json = DECODER.decode(code).map_err(|_| LinkError::Damaged)?;
        let offer: serde_json::Value = serde_json::from_slice(&json).map_err(|_| LinkError::Damaged)?;
        match offer["v"].as_u64() {
            Some(OFFER_VERSION) => {}
            Some(_) => return Err(LinkError::NewerVersion),
            None => return Err(LinkError::Damaged),
        }
        let offer: Offer = serde_json::from_value(offer).map_err(|_| LinkError::Damaged)?;
        if offer.scope.as_deref() != Some("mobile") {
            return Err(LinkError::NotMobile);
        }
        let pairing = Pairing {
            address: local_address(&offer.endpoint).ok_or(LinkError::NotThisComputer)?,
            orca_public_key: offer.public_key,
            device_token: offer.device_token,
            device_id: offer.paired_device_id.filter(|id| is_device_id(id)),
        };
        if pairing.is_valid() { Ok(pairing) } else { Err(LinkError::Damaged) }
    }

    pub(crate) fn public_key(&self) -> Option<[u8; 32]> {
        decode_key(&self.orca_public_key)
    }

    pub(crate) fn fingerprint(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("配對可序列化");
        STANDARD.encode(Sha256::digest(bytes))
    }

    fn is_valid(&self) -> bool {
        let token = self.device_token.as_str();
        self.address.ip().is_loopback()
            && self.address.port() != 0
            && self.public_key().is_some()
            && !token.is_empty()
            && token.len() <= MAX_TOKEN_LENGTH
            && self.device_id.as_deref().is_none_or(is_device_id)
    }
}

fn is_device_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('-') && id.len() <= MAX_DEVICE_ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn local_address(endpoint: &str) -> Option<SocketAddr> {
    let authority = endpoint.strip_prefix("ws://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let address: SocketAddr = match authority.strip_prefix("localhost:") {
        Some(port) => format!("127.0.0.1:{port}").parse().ok()?,
        None => authority.parse().ok()?,
    };
    address.ip().is_loopback().then_some(address)
}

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

    pub fn load(&self) -> io::Result<Option<Pairing>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        serde_json::from_str::<Pairing>(&text)
            .ok()
            .filter(Pairing::is_valid)
            .map(Some)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the Orca pairing file is malformed"))
    }

    pub fn save(&self, pairing: &Pairing) -> io::Result<()> {
        let bytes = serde_json::to_vec(pairing).expect("配對可序列化");
        crate::atomic_file::write_atomically_with_mode(&self.path, &bytes, Some(0o600))
    }

    pub fn remove(&self) -> io::Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

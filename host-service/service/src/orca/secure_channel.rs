use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::hkdf;
use salsa20::cipher::consts::U10;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

const CIPHER: &str = "aes-256-gcm";
const SALT_LABEL: &[u8] = b"orca-mobile-e2ee/v2/salt\0";
const INFO_LABEL: &[u8] = b"orca-mobile-e2ee/v2/session\0";
const IV_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const TEXT: u8 = 0;
const BINARY: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyRejection {
    DifferentOrca,
    Unsupported,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Client,
    Orca,
}

pub struct ClientHandshake {
    secret: StaticSecret,
    nonce: [u8; 32],
    orca_public_key: [u8; 32],
}

impl ClientHandshake {
    pub fn new(orca_public_key: [u8; 32]) -> std::io::Result<Self> {
        let random = || {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|error| std::io::Error::other(error.to_string()))?;
            Ok::<_, std::io::Error>(bytes)
        };
        Ok(Self::with_randomness(orca_public_key, random()?, random()?))
    }

    #[doc(hidden)]
    pub fn with_randomness(orca_public_key: [u8; 32], secret: [u8; 32], nonce: [u8; 32]) -> Self {
        ClientHandshake {
            secret: StaticSecret::from(secret),
            nonce,
            orca_public_key,
        }
    }

    pub fn hello(&self) -> String {
        hello(PublicKey::from(&self.secret).as_bytes(), &self.nonce).to_string()
    }

    pub fn accept(self, ready_text: &str) -> Result<SecureChannel, ReadyRejection> {
        let received: Value = serde_json::from_str(ready_text).map_err(|_| ReadyRejection::Unsupported)?;
        let key = |field: &str| received[field].as_str().and_then(decode_key);
        let orca_nonce = key("desktopNonceB64").ok_or(ReadyRejection::Unsupported)?;
        let orca_public_key = key("desktopPublicKeyB64").ok_or(ReadyRejection::Unsupported)?;
        if received != ready(&orca_public_key, &self.nonce, &orca_nonce) {
            return Err(ReadyRejection::Unsupported);
        }
        if orca_public_key != self.orca_public_key {
            return Err(ReadyRejection::DifferentOrca);
        }
        let client_public_key = PublicKey::from(&self.secret).to_bytes();
        SecureChannel::derive(
            Side::Client,
            &self.secret,
            &Parties {
                client_public_key,
                client_nonce: self.nonce,
                orca_public_key,
                orca_nonce,
            },
        )
        .ok_or(ReadyRejection::Unsupported)
    }
}

#[doc(hidden)]
pub fn answer_hello(hello_text: &str, orca_secret: [u8; 32], orca_nonce: [u8; 32]) -> Option<(String, SecureChannel)> {
    let received: Value = serde_json::from_str(hello_text).ok()?;
    let client_public_key = decode_key(received["clientPublicKeyB64"].as_str()?)?;
    let client_nonce = decode_key(received["clientNonceB64"].as_str()?)?;
    if received != hello(&client_public_key, &client_nonce) {
        return None;
    }
    let secret = StaticSecret::from(orca_secret);
    let orca_public_key = PublicKey::from(&secret).to_bytes();
    let channel = SecureChannel::derive(
        Side::Orca,
        &secret,
        &Parties {
            client_public_key,
            client_nonce,
            orca_public_key,
            orca_nonce,
        },
    )?;
    Some((ready(&orca_public_key, &client_nonce, &orca_nonce).to_string(), channel))
}

pub fn decode_key(text: &str) -> Option<[u8; 32]> {
    STANDARD.decode(text).ok()?.try_into().ok()
}

fn context() -> Value {
    json!({ "protocol": "orca-mobile-e2ee", "initiator": "mobile", "responder": "desktop", "transport": "direct" })
}

fn hello(client_public_key: &[u8; 32], client_nonce: &[u8; 32]) -> Value {
    json!({
        "type": "e2ee_hello",
        "v": 2,
        "clientPublicKeyB64": STANDARD.encode(client_public_key),
        "clientNonceB64": STANDARD.encode(client_nonce),
        "capabilities": { "framing": [2], "payloadKinds": ["text", "binary"], "ciphers": [CIPHER] },
        "context": context(),
    })
}

fn ready(orca_public_key: &[u8; 32], client_nonce: &[u8; 32], orca_nonce: &[u8; 32]) -> Value {
    json!({
        "type": "e2ee_ready",
        "v": 2,
        "desktopPublicKeyB64": STANDARD.encode(orca_public_key),
        "clientNonceB64": STANDARD.encode(client_nonce),
        "desktopNonceB64": STANDARD.encode(orca_nonce),
        "selection": { "framing": 2, "payloadKinds": ["text", "binary"], "cipher": CIPHER },
        "context": context(),
    })
}

struct Parties {
    client_public_key: [u8; 32],
    client_nonce: [u8; 32],
    orca_public_key: [u8; 32],
    orca_nonce: [u8; 32],
}

fn transcript(parties: &Parties) -> Vec<u8> {
    fn number(value: u32) -> Vec<u8> {
        value.to_be_bytes().to_vec()
    }
    fn length(bytes: &[u8]) -> Vec<u8> {
        number(u32::try_from(bytes.len()).expect("握手欄位都很短"))
    }
    fn list(values: &[&str]) -> Vec<u8> {
        let mut encoded = number(u32::try_from(values.len()).expect("清單都很短"));
        for value in values {
            encoded.extend(length(value.as_bytes()));
            encoded.extend(value.as_bytes());
        }
        encoded
    }
    let mut encoded = Vec::new();
    let mut field = |name: &str, value: &[u8]| {
        encoded.extend(length(name.as_bytes()));
        encoded.extend(name.as_bytes());
        encoded.extend(length(value));
        encoded.extend(value);
    };
    let contexts = [
        ("protocol", "orca-mobile-e2ee"),
        ("initiator", "mobile"),
        ("responder", "desktop"),
        ("transport", "direct"),
        ("relay-host-id", ""),
    ];
    let payload_kinds = list(&["text", "binary"]);
    field("domain", b"orca-mobile-e2ee/v2/transcript");
    field("mobile-to-desktop.type", b"e2ee_hello");
    field("mobile-to-desktop.version", &number(2));
    field("mobile-to-desktop.client-public-key", &parties.client_public_key);
    field("mobile-to-desktop.client-nonce", &parties.client_nonce);
    field("mobile-to-desktop.capabilities.framing", &[number(1), number(2)].concat());
    field("mobile-to-desktop.capabilities.payload-kinds", &payload_kinds);
    field("mobile-to-desktop.capabilities.ciphers", &list(&[CIPHER]));
    for (name, value) in contexts {
        field(&format!("mobile-to-desktop.context.{name}"), value.as_bytes());
    }
    field("desktop-to-mobile.type", b"e2ee_ready");
    field("desktop-to-mobile.version", &number(2));
    field("desktop-to-mobile.desktop-public-key", &parties.orca_public_key);
    field("desktop-to-mobile.client-nonce-echo", &parties.client_nonce);
    field("desktop-to-mobile.desktop-nonce", &parties.orca_nonce);
    field("desktop-to-mobile.selection.framing", &number(2));
    field("desktop-to-mobile.selection.payload-kinds", &payload_kinds);
    field("desktop-to-mobile.selection.cipher", CIPHER.as_bytes());
    for (name, value) in contexts {
        field(&format!("desktop-to-mobile.context.{name}"), value.as_bytes());
    }
    encoded
}

struct KeyMaterial;

impl hkdf::KeyType for KeyMaterial {
    fn len(&self) -> usize {
        96
    }
}

pub struct SecureChannel {
    side: Side,
    sealing: LessSafeKey,
    opening: LessSafeKey,
    session_id: [u8; 32],
    transcript_hash: String,
    sent: u64,
    received: u64,
}

impl SecureChannel {
    fn derive(side: Side, secret: &StaticSecret, parties: &Parties) -> Option<Self> {
        let peer = match side {
            Side::Client => parties.orca_public_key,
            Side::Orca => parties.client_public_key,
        };
        let shared = secret.diffie_hellman(&PublicKey::from(peer));
        if !shared.was_contributory() {
            return None;
        }
        let box_key = salsa20::hsalsa::<U10>(shared.as_bytes().into(), &Default::default());
        let transcript_hash = Sha256::digest(transcript(parties));
        let salt = Sha256::new()
            .chain_update(SALT_LABEL)
            .chain_update(parties.client_nonce)
            .chain_update(parties.orca_nonce)
            .finalize();
        let mut material = [0u8; 96];
        hkdf::Salt::new(hkdf::HKDF_SHA256, &salt)
            .extract(&box_key)
            .expand(&[INFO_LABEL, &transcript_hash], KeyMaterial)
            .and_then(|expanded| expanded.fill(&mut material))
            .ok()?;
        let key = |bytes: &[u8]| UnboundKey::new(&AES_256_GCM, bytes).map(LessSafeKey::new).ok();
        let (client_to_orca, orca_to_client) = (key(&material[..32])?, key(&material[32..64])?);
        let (sealing, opening) = match side {
            Side::Client => (client_to_orca, orca_to_client),
            Side::Orca => (orca_to_client, client_to_orca),
        };
        Some(SecureChannel {
            side,
            sealing,
            opening,
            session_id: material[64..].try_into().expect("剛好 32 bytes"),
            transcript_hash: STANDARD.encode(transcript_hash),
            sent: 0,
            received: 0,
        })
    }

    pub fn transcript_hash(&self) -> &str {
        &self.transcript_hash
    }

    pub fn seal(&mut self, plaintext: &str) -> String {
        STANDARD.encode(self.seal_kind(TEXT, plaintext.as_bytes()))
    }

    #[doc(hidden)]
    pub fn seal_binary(&mut self, plaintext: &[u8]) -> Vec<u8> {
        self.seal_kind(BINARY, plaintext)
    }

    pub fn open(&mut self, frame: &str) -> Option<String> {
        String::from_utf8(self.open_kind(TEXT, &STANDARD.decode(frame).ok()?)?).ok()
    }

    pub fn open_binary(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        self.open_kind(BINARY, frame)
    }

    fn seal_kind(&mut self, kind: u8, plaintext: &[u8]) -> Vec<u8> {
        let (iv, header) = self.frame(self.side, kind, self.sent);
        self.sent += 1;
        let mut ciphertext = plaintext.to_vec();
        let tag = self
            .sealing
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv), Aad::from(header), &mut ciphertext)
            .expect("訊息長度在 AES-GCM 的上限內");
        [&iv[..], tag.as_ref(), &ciphertext].concat()
    }

    fn open_kind(&mut self, kind: u8, frame: &[u8]) -> Option<Vec<u8>> {
        let other = match self.side {
            Side::Client => Side::Orca,
            Side::Orca => Side::Client,
        };
        let (iv, header) = self.frame(other, kind, self.received);
        let (received_iv, sealed) = frame.split_at_checked(IV_BYTES)?;
        let (tag, ciphertext) = sealed.split_at_checked(TAG_BYTES)?;
        if received_iv != iv {
            return None;
        }
        let mut buffer = [ciphertext, tag].concat();
        let length = self
            .opening
            .open_in_place(Nonce::assume_unique_for_key(iv), Aad::from(header), &mut buffer)
            .ok()?
            .len();
        buffer.truncate(length);
        self.received += 1;
        Some(buffer)
    }

    fn frame(&self, sender: Side, kind: u8, counter: u64) -> ([u8; IV_BYTES], [u8; 42]) {
        let direction = match sender {
            Side::Client => 0,
            Side::Orca => 1,
        };
        let counter = counter.to_be_bytes();
        let mut iv = [0u8; IV_BYTES];
        iv[..2].copy_from_slice(&self.session_id[..2]);
        iv[2] = 2;
        iv[3] = (direction << 1) | kind;
        iv[4..].copy_from_slice(&counter);
        let mut header = [0u8; 42];
        header[..32].copy_from_slice(&self.session_id);
        header[32] = direction;
        header[33] = kind;
        header[34..].copy_from_slice(&counter);
        (iv, header)
    }
}

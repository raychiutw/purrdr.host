//! 中繼握手的 client 端(ADR-0027、ADR-0030):明文協商、核對主機指紋、ML-KEM-768 加 Noise NKpsk0 發起端,不碰網路。
//! 主機公鑰取自主機的明文回覆;它的指紋與預期不符就停止,不產生 Noise 第一則。

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey};
use ml_kem::{Decapsulate, KeyExport, Seed};
use purrdr_relay_wire::frame::{Frame, FrameDecoder, encode};
use purrdr_relay_wire::negotiation::{
    ERROR_DEVICE_LIMIT, ERROR_OVERLOADED, ERROR_UNSUPPORTED_SUITE, ERROR_UNSUPPORTED_VERSION, SUITE_MLKEM768_NKPSK0, VERSION, prologue, protocol_name,
};
use purrdr_relay_wire::pairing_code::HandshakeHash;
use purrdr_relay_wire::pairing_wire::host_fingerprint;
use serde::Deserialize;
use snow::params::NoiseParams;
use snow::{Builder, HandshakeState, TransportState};

const MAXIMUM_REPLY_BYTES: usize = 8192;
const NOISE_TAG_BYTES: usize = 16;
const HANDSHAKE_BUFFER_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandshakeError {
    /// 主機出示的公鑰不是預期的那一把。
    FingerprintMismatch,
    /// 主機以明文說明不接這條連線。
    VersionUnsupported,
    DeviceLimit,
    Overloaded,
    Failed,
}

struct Randomness {
    /// ML-KEM-768 的種子(FIPS 203 的 d ∥ z)。
    kem_seed: [u8; 64],
    #[cfg(test)]
    noise_ephemeral: Option<[u8; 32]>,
}

impl Randomness {
    fn fresh() -> Result<Self, HandshakeError> {
        let mut kem_seed = [0; 64];
        getrandom::fill(&mut kem_seed).map_err(|_| HandshakeError::Failed)?;
        Ok(Randomness {
            kem_seed,
            #[cfg(test)]
            noise_ephemeral: None,
        })
    }
}

#[derive(Deserialize)]
struct HostReply {
    v: u32,
    suite: String,
    kem_ciphertext: String,
    host_public_key: String,
}

#[derive(Deserialize)]
struct Refusal {
    error: RefusalReason,
}

#[derive(Deserialize)]
struct RefusalReason {
    code: String,
}

/// 主機沒有照步驟回覆時的原因。
fn refusal(message: &[u8]) -> HandshakeError {
    let code = serde_json::from_slice(message).map(|refusal: Refusal| refusal.error.code).unwrap_or_default();
    match code.as_str() {
        ERROR_UNSUPPORTED_VERSION | ERROR_UNSUPPORTED_SUITE => HandshakeError::VersionUnsupported,
        ERROR_DEVICE_LIMIT => HandshakeError::DeviceLimit,
        ERROR_OVERLOADED => HandshakeError::Overloaded,
        _ => HandshakeError::Failed,
    }
}

/// 握手第一步:要送出的明文協商與等主機回覆的狀態。
pub(crate) struct ClientHello {
    offered: Vec<String>,
    decapsulation_key: DecapsulationKey,
    encapsulation_key: Vec<u8>,
    #[cfg(test)]
    noise_ephemeral: Option<[u8; 32]>,
}

impl ClientHello {
    pub(crate) fn new() -> Result<Self, HandshakeError> {
        Ok(ClientHello::with(Randomness::fresh()?, vec![SUITE_MLKEM768_NKPSK0.to_owned()]))
    }

    fn with(randomness: Randomness, offered: Vec<String>) -> Self {
        let decapsulation_key = DecapsulationKey::from_seed(Seed::from(randomness.kem_seed));
        let encapsulation_key = decapsulation_key.encapsulation_key().to_bytes().as_slice().to_vec();
        ClientHello {
            offered,
            decapsulation_key,
            encapsulation_key,
            #[cfg(test)]
            noise_ephemeral: randomness.noise_ephemeral,
        }
    }

    pub(crate) fn message(&self) -> Vec<u8> {
        format!(
            r#"{{"v":{VERSION},"suites":{},"kem_public_key":"{}"}}"#,
            serde_json::json!(self.offered),
            BASE64.encode(&self.encapsulation_key)
        )
        .into_bytes()
    }

    /// 處理主機的明文回覆,回要送出的 Noise 第一則。指紋在產生它之前核對。
    pub(crate) fn answer(self, reply: &[u8], expected_fingerprint: &str) -> Result<(AwaitingHost, Vec<u8>), HandshakeError> {
        if reply.len() > MAXIMUM_REPLY_BYTES {
            return Err(HandshakeError::Failed);
        }
        let reply: HostReply = serde_json::from_slice(reply).map_err(|_| refusal(reply))?;
        let host_public_key = key_from_hex(&reply.host_public_key).ok_or(HandshakeError::Failed)?;
        if host_fingerprint(&host_public_key) != expected_fingerprint {
            return Err(HandshakeError::FingerprintMismatch);
        }
        if reply.v != VERSION || !self.offered.contains(&reply.suite) {
            return Err(HandshakeError::Failed);
        }
        let ciphertext = BASE64.decode(&reply.kem_ciphertext).map_err(|_| HandshakeError::Failed)?;
        let shared_secret = self
            .decapsulation_key
            .decapsulate(&Ciphertext::try_from(ciphertext.as_slice()).map_err(|_| HandshakeError::Failed)?);
        let prologue = prologue(VERSION, &self.offered, &reply.suite, &self.encapsulation_key, &ciphertext);
        let params: NoiseParams = protocol_name(&reply.suite).and_then(|name| name.parse().ok()).ok_or(HandshakeError::Failed)?;
        let psk: [u8; 32] = shared_secret.as_slice().try_into().map_err(|_| HandshakeError::Failed)?;
        let builder = Builder::new(params)
            .remote_public_key(&host_public_key)
            .and_then(|builder| builder.psk(0, &psk))
            .and_then(|builder| builder.prologue(&prologue))
            .map_err(|_| HandshakeError::Failed)?;
        #[cfg(test)]
        let builder = match &self.noise_ephemeral {
            Some(ephemeral) => builder.fixed_ephemeral_key_for_testing_only(ephemeral),
            None => builder,
        };
        let mut handshake = builder.build_initiator().map_err(|_| HandshakeError::Failed)?;
        let mut message = [0; HANDSHAKE_BUFFER_BYTES];
        let length = handshake.write_message(&[], &mut message).map_err(|_| HandshakeError::Failed)?;
        Ok((AwaitingHost { handshake }, message[..length].to_vec()))
    }
}

/// 只收 64 位小寫 hex。
pub(crate) fn key_from_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return None;
    }
    let mut key = [0; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(key)
}

/// 已送出 Noise 第一則,等主機的第二則。
pub(crate) struct AwaitingHost {
    handshake: HandshakeState,
}

impl AwaitingHost {
    pub(crate) fn finish(mut self, message: &[u8]) -> Result<SecureChannel, HandshakeError> {
        let mut payload = [0; HANDSHAKE_BUFFER_BYTES];
        self.handshake.read_message(message, &mut payload).map_err(|_| refusal(message))?;
        Ok(SecureChannel {
            handshake_hash: self.handshake.get_handshake_hash().try_into().map_err(|_| HandshakeError::Failed)?,
            transport: self.handshake.into_transport_mode().map_err(|_| HandshakeError::Failed)?,
            decoder: FrameDecoder::default(),
        })
    }
}

/// 完成握手的加密通道;密文的送出與讀取順序要與加解密順序一致。
pub(crate) struct SecureChannel {
    handshake_hash: HandshakeHash,
    transport: TransportState,
    decoder: FrameDecoder,
}

impl SecureChannel {
    pub(crate) fn handshake_hash(&self) -> &HandshakeHash {
        &self.handshake_hash
    }

    pub(crate) fn seal(&mut self, frame: &Frame) -> Result<Vec<Vec<u8>>, HandshakeError> {
        encode(frame)
            .iter()
            .map(|plaintext| {
                let mut ciphertext = vec![0; plaintext.len() + NOISE_TAG_BYTES];
                let length = self.transport.write_message(plaintext, &mut ciphertext).map_err(|_| HandshakeError::Failed)?;
                ciphertext.truncate(length);
                Ok(ciphertext)
            })
            .collect()
    }

    /// 文字訊息還沒收完最後一段時回 `None`。
    pub(crate) fn open(&mut self, ciphertext: &[u8]) -> Result<Option<Frame>, HandshakeError> {
        let mut plaintext = vec![0; ciphertext.len()];
        let length = self.transport.read_message(ciphertext, &mut plaintext).map_err(|_| HandshakeError::Failed)?;
        self.decoder.decode(&plaintext[..length]).map_err(|_| HandshakeError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use purrdr_relay_wire::frame::Frame;
    use serde_json::Value;

    use super::*;

    fn vectors() -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-handshake/vectors.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn unhex(value: &Value) -> Vec<u8> {
        let text = value.as_str().unwrap();
        (0..text.len() / 2)
            .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
            .collect()
    }

    fn start(vectors: &Value, case: &Value) -> ClientHello {
        let offered: Vec<String> = serde_json::from_value(case["offered_suites"].clone()).unwrap();
        let randomness = Randomness {
            kem_seed: unhex(&vectors["inputs"]["app_kem_seed_d_z"]).try_into().unwrap(),
            noise_ephemeral: Some(unhex(&vectors["inputs"]["app_noise_ephemeral_secret"]).try_into().unwrap()),
        };
        ClientHello::with(randomness, offered)
    }

    fn fingerprint(vectors: &Value) -> &str {
        vectors["inputs"]["host_fingerprint"].as_str().unwrap()
    }

    fn host_reply(case: &Value) -> &[u8] {
        case["host_reply"].as_str().unwrap().as_bytes()
    }

    #[test]
    fn successful_handshakes_match_the_vectors_byte_for_byte() {
        let vectors = vectors();
        for name in ["success", "success_with_extra_suites"] {
            let case = &vectors["cases"][name];
            let hello = start(&vectors, case);
            assert_eq!(hello.message(), case["hello_sent_by_app"].as_str().unwrap().as_bytes(), "{name}");
            let (waiting, first) = hello.answer(host_reply(case), fingerprint(&vectors)).unwrap();
            assert_eq!(first, unhex(&case["noise_message_1"]), "{name}");
            let mut channel = waiting.finish(&unhex(&case["noise_message_2"])).unwrap();

            let token = vectors["inputs"]["device_token"].as_str().unwrap().to_owned();
            assert_eq!(
                channel.seal(&Frame::Auth(token)),
                Ok(vec![unhex(&case["app_first_encrypted_auth_frame"])]),
                "{name}"
            );
            let text = Frame::Text(r#"{"type":"hello"}"#.to_owned());
            assert!(channel.open(&unhex(&case["host_first_encrypted_text_frame"])) == Ok(Some(text)), "{name}");
        }
    }

    #[test]
    fn a_fingerprint_mismatch_produces_no_noise_message() {
        let vectors = vectors();
        let case = &vectors["cases"]["fingerprint_mismatch"];
        let hello = start(&vectors, case);
        assert_eq!(hello.message(), case["hello_sent_by_app"].as_str().unwrap().as_bytes());
        let answered = hello.answer(host_reply(case), case["qr_host_fingerprint"].as_str().unwrap());
        assert_eq!(answered.err(), Some(HandshakeError::FingerprintMismatch));
    }

    #[test]
    fn suites_changed_by_the_relay_still_give_the_first_message_of_the_vectors() {
        let vectors = vectors();
        for name in ["relay_added_a_suite", "relay_reordered_suites"] {
            let case = &vectors["cases"][name];
            let (_, first) = start(&vectors, case).answer(host_reply(case), fingerprint(&vectors)).unwrap();
            assert_eq!(first, unhex(&case["noise_message_1"]), "{name}");
        }
    }

    #[test]
    fn a_reply_that_is_not_a_valid_answer_to_our_hello_fails() {
        let vectors = vectors();
        let case = &vectors["cases"]["success"];
        let reply = case["host_reply"].as_str().unwrap();
        let without_key = reply.replace("host_public_key", "other");
        let bad = [
            String::new(),
            "not json".to_owned(),
            r#"{"v":1,"error":{"code":"relay_handshake_failed","message":"x"}}"#.to_owned(),
            reply.replace(r#""v":1"#, r#""v":2"#),
            reply.replace("mlkem768-nkpsk0", "nk-only"),
            reply.replace(r#""kem_ciphertext":""#, r#""kem_ciphertext":"AAAA"#),
            without_key,
            reply.replace(r#""host_public_key":"1"#, r#""host_public_key":""#),
        ];
        for (index, text) in bad.iter().enumerate() {
            assert_ne!(text, reply, "第 {index} 個沒有改到");
            let answered = start(&vectors, case).answer(text.as_bytes(), fingerprint(&vectors));
            assert_eq!(answered.err(), Some(HandshakeError::Failed), "第 {index} 個");
        }
    }

    #[test]
    fn a_tampered_second_message_fails() {
        let vectors = vectors();
        let case = &vectors["cases"]["success"];
        for index in [0, 40] {
            let (waiting, _) = start(&vectors, case).answer(host_reply(case), fingerprint(&vectors)).unwrap();
            let mut second = unhex(&case["noise_message_2"]);
            second[index] ^= 1;
            assert_eq!(waiting.finish(&second).err(), Some(HandshakeError::Failed));
        }
    }

    #[test]
    fn every_handshake_uses_fresh_randomness() {
        let vectors = vectors();
        let case = &vectors["cases"]["success"];
        let (first, second) = (ClientHello::new().unwrap(), ClientHello::new().unwrap());
        assert_ne!(first.message(), second.message());
        let noise = |hello: ClientHello| hello.answer(host_reply(case), fingerprint(&vectors)).unwrap().1;
        assert_ne!(noise(first)[..32], noise(second)[..32]);
    }
}

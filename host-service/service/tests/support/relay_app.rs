//! 測試用的「app 端」握手(raychiutw/purrdr.host#219、ADR-0027):照規格獨立寫一份(不重用主機的實作)，
//! 同時是 iOS 端對拍測試向量時的參考實作。

#![allow(dead_code)]

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey};
use ml_kem::{Decapsulate, KeyExport, Seed};
use serde_json::Value;
use sha2::{Digest, Sha256};
use snow::{Builder, TransportState};

/// 配對連結(精簡格式)裡的配對用 app 金鑰 `ak`(base64url,43 字元)解成 64 位小寫 hex。
pub fn pairing_app_key_of_link(link: &str) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let compact = link.split("&ak=").nth(1).expect("連結帶配對用 app 金鑰").split('&').next().unwrap();
    URL_SAFE_NO_PAD
        .decode(compact)
        .expect("ak 是 base64url")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub const SUITE: &str = "mlkem768-nkpsk0-x25519-chachapoly-sha256-v1";
pub const NOISE_NAME: &str = "Noise_NKpsk0_25519_ChaChaPoly_SHA256";

/// prologue 的編碼，照 ADR-0027:前綴、版本、suites 個數、每個 suite、選定 suite、kem 公鑰、kem 密文，數字 u32 大端，變長欄位前接 u32 大端長度。
pub fn prologue(version: u32, offered: &[String], selected: &str, kem_public_key: &[u8], kem_ciphertext: &[u8]) -> Vec<u8> {
    let mut bytes = b"purrdr-relay-prologue-v1\0".to_vec();
    bytes.extend_from_slice(&version.to_be_bytes());
    bytes.extend_from_slice(&(offered.len() as u32).to_be_bytes());
    for suite in offered {
        bytes.extend_from_slice(&(suite.len() as u32).to_be_bytes());
        bytes.extend_from_slice(suite.as_bytes());
    }
    for field in [selected.as_bytes(), kem_public_key, kem_ciphertext] {
        bytes.extend_from_slice(&(field.len() as u32).to_be_bytes());
        bytes.extend_from_slice(field);
    }
    bytes
}

/// 新裝置對自己亂數的承諾(`fixtures/relay-pairing-code/README.md`),64 位小寫 hex。
pub fn pairing_commitment(handshake_hash: &[u8], device_nonce: &[u8; 32]) -> String {
    lowercase_hex(&Sha256::digest([b"purrdr-pair-commit-v1\0", handshake_hash, device_nonce].concat()))
}

/// 雙方各自算出的 6 位數驗證碼;HMAC-SHA256 照 RFC 2104 展開(金鑰固定 32 bytes)。
pub fn pairing_code(handshake_hash: &[u8], device_nonce: &[u8; 32], host_nonce: &[u8; 32]) -> String {
    assert_eq!(handshake_hash.len(), 32);
    let mut key = [0u8; 64];
    key[..32].copy_from_slice(handshake_hash);
    let inner = Sha256::digest([&key.map(|byte| byte ^ 0x36)[..], b"purrdr-pair-code-v1\0", device_nonce, host_nonce].concat());
    let mac = Sha256::digest([&key.map(|byte| byte ^ 0x5c)[..], &inner[..]].concat());
    let number = mac[..8].iter().fold(0u64, |number, byte| (number << 8) | u64::from(*byte));
    format!("{:06}", number % 1_000_000)
}

pub fn lowercase_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 精簡連結裡 43 字元的 base64url 解成 64 位小寫 hex。
pub fn hex_of_base64url(text: &str) -> String {
    lowercase_hex(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text).unwrap())
}

/// 64 位小寫 hex 解成 32 bytes。
pub fn nonce_from_hex(text: &str) -> [u8; 32] {
    assert!(text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')), "{text}");
    std::array::from_fn(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
}

/// 主機 Noise 靜態公鑰(32 bytes 原始位元組)的 SHA-256,小寫 hex:QR 的 `host_fingerprint`(ADR-0030)。
pub fn fingerprint(host_public_key: &[u8]) -> String {
    Sha256::digest(host_public_key).iter().map(|byte| format!("{byte:02x}")).collect()
}

pub struct App {
    dk: DecapsulationKey,
    pub kem_public_key: Vec<u8>,
}

/// app 端握手進行中:送出的 suites、等主機回的 Noise 第二則。
pub struct AppHandshake {
    handshake: snow::HandshakeState,
    pub prologue: Vec<u8>,
    pub shared_secret: [u8; 32],
    pub kem_ciphertext: Vec<u8>,
    pub noise_message_1: Vec<u8>,
}

impl App {
    pub fn from_seed(seed: [u8; 64]) -> Self {
        let dk = DecapsulationKey::from_seed(Seed::try_from(&seed[..]).unwrap());
        let kem_public_key = dk.encapsulation_key().to_bytes().as_slice().to_vec();
        App { dk, kem_public_key }
    }

    /// 第一則明文(app → 主機)。
    pub fn hello(&self, version: u64, suites: &[&str]) -> String {
        format!(
            r#"{{"v":{version},"suites":{},"kem_public_key":"{}"}}"#,
            serde_json::to_string(suites).unwrap(),
            BASE64.encode(&self.kem_public_key)
        )
    }

    /// 收到主機的明文回覆後:主機靜態公鑰取自回覆的 `host_public_key`(app 只有 QR 的指紋,沒有公鑰),
    /// 先驗 SHA-256(公鑰) 等於 QR 的 `host_fingerprint`,不符就在送出 Noise 第一則**之前**中止(ADR-0030);
    /// 再解封裝、算 prologue 與 Noise 第一則。`offered` 是 app 自己送出的列表(不是中繼轉給主機的那份)。
    pub fn answer(&self, offered: &[&str], reply: &str, qr_host_fingerprint: &str, ephemeral: Option<[u8; 32]>) -> Result<AppHandshake, String> {
        let value: Value = serde_json::from_str(reply).map_err(|error| error.to_string())?;
        if let Some(code) = value["error"]["code"].as_str() {
            return Err(code.to_owned());
        }
        let key_hex = value["host_public_key"].as_str().ok_or("no host_public_key")?;
        let is_lowercase_hex = key_hex.len() == 64 && key_hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if !is_lowercase_hex {
            return Err("malformed host_public_key".to_owned());
        }
        let mut host_public_key = [0u8; 32];
        for (index, byte) in host_public_key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&key_hex[index * 2..index * 2 + 2], 16).unwrap();
        }
        if fingerprint(&host_public_key) != qr_host_fingerprint {
            return Err("host_fingerprint_mismatch".to_owned());
        }
        self.answer_with_key(offered, reply, &host_public_key, ephemeral)
    }

    /// 與 `answer` 相同,但直接給定 Noise 的遠端靜態公鑰、不驗指紋(測試「app 釘錯公鑰時 Noise 本身也會失敗」)。
    pub fn answer_with_key(&self, offered: &[&str], reply: &str, host_public_key: &[u8; 32], ephemeral: Option<[u8; 32]>) -> Result<AppHandshake, String> {
        let reply: Value = serde_json::from_str(reply).map_err(|error| error.to_string())?;
        if let Some(code) = reply["error"]["code"].as_str() {
            return Err(code.to_owned());
        }
        let selected = reply["suite"].as_str().ok_or("no suite")?;
        if selected != SUITE {
            return Err(format!("unexpected suite {selected}"));
        }
        let kem_ciphertext = BASE64
            .decode(reply["kem_ciphertext"].as_str().ok_or("no ciphertext")?)
            .map_err(|error| error.to_string())?;
        // ML-KEM 隱式拒絕:密文被改動時不報錯，只得到另一把 secret，由 Noise 層失敗。
        let shared = self
            .dk
            .decapsulate(&Ciphertext::try_from(kem_ciphertext.as_slice()).map_err(|_| "bad ciphertext length")?);
        let mut shared_secret = [0u8; 32];
        shared_secret.copy_from_slice(shared.as_ref());
        let offered: Vec<String> = offered.iter().map(|suite| (*suite).to_owned()).collect();
        let prologue = prologue(1, &offered, selected, &self.kem_public_key, &kem_ciphertext);
        let mut builder = Builder::new(NOISE_NAME.parse().unwrap())
            .remote_public_key(host_public_key)
            .unwrap()
            .psk(0, &shared_secret)
            .unwrap()
            .prologue(&prologue)
            .unwrap();
        if let Some(ephemeral) = &ephemeral {
            builder = builder.fixed_ephemeral_key_for_testing_only(ephemeral);
        }
        let mut handshake = builder.build_initiator().unwrap();
        let mut message = [0u8; 256];
        let length = handshake.write_message(&[], &mut message).unwrap();
        Ok(AppHandshake {
            handshake,
            prologue,
            shared_secret,
            kem_ciphertext,
            noise_message_1: message[..length].to_vec(),
        })
    }
}

impl AppHandshake {
    /// 收到主機的 Noise 第二則，進入傳輸模式。
    pub fn finish(mut self, message_2: &[u8]) -> Result<(AppChannel, Vec<u8>), String> {
        let mut payload = [0u8; 256];
        self.handshake.read_message(message_2, &mut payload).map_err(|error| error.to_string())?;
        let handshake_hash = self.handshake.get_handshake_hash().to_vec();
        Ok((
            AppChannel {
                transport: self.handshake.into_transport_mode().unwrap(),
            },
            handshake_hash,
        ))
    }
}

pub struct AppChannel {
    transport: TransportState,
}

impl AppChannel {
    fn seal(&mut self, kind: u8, content: &[u8]) -> Vec<u8> {
        let mut plaintext = vec![kind];
        plaintext.extend_from_slice(content);
        let mut ciphertext = vec![0u8; plaintext.len() + 16];
        let length = self.transport.write_message(&plaintext, &mut ciphertext).unwrap();
        ciphertext.truncate(length);
        ciphertext
    }

    /// 加密通道裡的第一個訊息:裝置權杖(種類 5)。
    pub fn auth(&mut self, token: &str) -> Vec<u8> {
        self.seal(5, token.as_bytes())
    }

    /// 種類 11 的明文(Noise 加密之前):`[11][UTF-8 JSON]`,欄位順序照 fixtures/relay-pairing/README.md,獨立於主機實作。
    pub fn pairing_request_plaintext(pairing_code: &str, device_name: &str, device_approval: bool) -> Vec<u8> {
        let json = format!(
            r#"{{"v":1,"pairing_code":{},"device_name":{},"device_approval":{device_approval}}}"#,
            serde_json::to_string(pairing_code).unwrap(),
            serde_json::to_string(device_name).unwrap(),
        );
        let mut plaintext = vec![11];
        plaintext.extend_from_slice(json.as_bytes());
        plaintext
    }

    /// 種類 11:配對請求,取代種類 5 的裝置權杖,是握手後的第一個加密訊息。
    pub fn pairing_request(&mut self, pairing_code: &str, device_name: &str, device_approval: bool) -> Vec<u8> {
        let plaintext = Self::pairing_request_plaintext(pairing_code, device_name, device_approval);
        self.seal(plaintext[0], &plaintext[1..])
    }

    /// 種類 11,內容原樣(測試版本不認得、格式錯誤的請求)。
    pub fn pairing_request_raw(&mut self, json: &str) -> Vec<u8> {
        self.seal(11, json.as_bytes())
    }

    /// 任意種類的一則訊息,內容原樣。
    pub fn raw(&mut self, kind: u8, content: &str) -> Vec<u8> {
        self.seal(kind, content.as_bytes())
    }

    /// 解主機送來的一則配對狀態(種類 12):回 JSON 原文位元組與解析結果;種類不是 12 就失敗。
    pub fn open_pairing_status(&mut self, ciphertext: &[u8]) -> Result<(Vec<u8>, Value), String> {
        let (kind, content) = self.open(ciphertext)?;
        if kind != 12 {
            return Err(format!("expected kind 12, got {kind}"));
        }
        let value = serde_json::from_slice(&content).map_err(|error| error.to_string())?;
        Ok((content, value))
    }

    /// 一則文字訊息(種類 1 = 最後一段;只給 65518 bytes 以內的)。
    pub fn text(&mut self, text: &str) -> Vec<u8> {
        self.seal(1, text.as_bytes())
    }

    /// 文字訊息切成多段(種類 0 = 還有後續，1 = 最後一段)。
    pub fn text_in_parts(&mut self, text: &str, part_size: usize) -> Vec<Vec<u8>> {
        let chunks: Vec<&[u8]> = text.as_bytes().chunks(part_size).collect();
        let last = chunks.len() - 1;
        chunks
            .iter()
            .enumerate()
            .map(|(index, chunk)| self.seal(u8::from(index == last), chunk))
            .collect()
    }

    pub fn ping(&mut self) -> Vec<u8> {
        self.seal(2, &[])
    }

    /// 種類 4:關閉(big-endian 的代碼,接著原因)。
    pub fn close(&mut self, code: u16, reason: &str) -> Vec<u8> {
        self.seal(4, &[&code.to_be_bytes(), reason.as_bytes()].concat())
    }

    /// 種類 6:接回請求(ADR-0029),緊接在裝置權杖之後。照規格獨立組 JSON。
    pub fn resume_request(&mut self, session_id: [u8; 16], last_received_seq: u64) -> Vec<u8> {
        let hex: String = session_id.iter().map(|byte| format!("{byte:02x}")).collect();
        self.seal(
            6,
            format!(r#"{{"v":1,"session_id":"{hex}","last_received_seq":{last_received_seq}}}"#).as_bytes(),
        )
    }

    /// 種類 6,內容原樣(測試版本不認得、格式錯誤的請求)。
    pub fn resume_request_raw(&mut self, json: &str) -> Vec<u8> {
        self.seal(6, json.as_bytes())
    }

    /// 一則有序號文字(種類 9 = 最後一段;只給 65510 bytes 以內的)。
    pub fn sequenced(&mut self, seq: u64, text: &str) -> Vec<u8> {
        let mut content = seq.to_be_bytes().to_vec();
        content.extend_from_slice(text.as_bytes());
        self.seal(9, &content)
    }

    /// 有序號文字切成多段(種類 8 = 還有後續,9 = 最後一段),每段帶同一個序號。
    pub fn sequenced_in_parts(&mut self, seq: u64, text: &str, part_size: usize) -> Vec<Vec<u8>> {
        let chunks: Vec<&[u8]> = text.as_bytes().chunks(part_size).collect();
        let last = chunks.len() - 1;
        chunks
            .iter()
            .enumerate()
            .map(|(index, chunk)| {
                let mut content = seq.to_be_bytes().to_vec();
                content.extend_from_slice(chunk);
                self.seal(if index == last { 9 } else { 8 }, &content)
            })
            .collect()
    }

    /// 種類 10:累積 ack。
    pub fn ack(&mut self, through: u64) -> Vec<u8> {
        self.seal(10, &through.to_be_bytes())
    }

    /// 解主機送來的一則密文:(種類, 內容)。
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<(u8, Vec<u8>), String> {
        let mut plaintext = vec![0u8; ciphertext.len()];
        let length = self.transport.read_message(ciphertext, &mut plaintext).map_err(|error| error.to_string())?;
        Ok((plaintext[0], plaintext[1..length].to_vec()))
    }
}

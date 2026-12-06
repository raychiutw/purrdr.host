//! 中繼通道的端對端握手(raychiutw/purrdr.host#219、ADR-0027):suite 協商、ML-KEM-768 加 Noise NKpsk0 響應端，不碰網路。
//!
//! 一條 app 連線的流程(全部經中繼服務轉送;中繼服務看得到的只有第 1、2 步的明文協商與之後的密文):
//! 1. app → 主機(明文):`{"v":1,"suites":[…],"kem_public_key":"<base64>"}`(每次握手 app 產生臨時 ML-KEM-768 金鑰)。
//! 2. 主機 → app(明文):`{"v":1,"suite":"…","kem_ciphertext":"<base64>"}`;不認得的版本、沒有共同的 suite 回帶錯誤碼的 JSON，不退回。
//! 3. 雙方以 ML-KEM 的 shared secret(32 bytes)當 `Noise_NKpsk0_25519_ChaChaPoly_SHA256` 的 PSK，靜態金鑰是主機身分金鑰;
//!    prologue 綁定版本、整份 suites、選定的 suite、kem 公鑰與密文:中繼服務改動任何一項，Noise 握手必然失敗。
//! 4. app → 主機 Noise 第一則(`-> psk, e, es`)、主機 → app 第二則(`<- e, ee`)後進入傳輸模式(+1 個 RTT)。
//! 5. 傳輸模式每則 Noise 訊息的明文是 `[種類 1 byte][內容]`(見 `Frame`);app 的第一個加密訊息是裝置權杖。

use std::io;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{sink, stream};
use ml_kem::array::Array;
use ml_kem::array::sizes::U32;
use ml_kem::ml_kem_768::EncapsulationKey;
use ml_kem::{Key, KeyExport};
use serde::Deserialize;
use serde_json::json;
use snow::params::NoiseParams;
use snow::{Builder, TransportState};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::session::{ByteChannel, Handshake};
use crate::transport::{Channel, ChannelClosed, InboundFrame, OutboundFrame};

/// 協商格式的版本。
pub const VERSION: u32 = 1;

/// 目前唯一的 suite:ML-KEM-768 的 shared secret 當 `Noise_NKpsk0_25519_ChaChaPoly_SHA256` 的 PSK。
/// suite id 與 Noise 協定名稱一一對應(`protocol_name`)，日後加 suite 是新增 id 與名稱，不是破壞性變更。
pub const SUITE_MLKEM768_NKPSK0: &str = "mlkem768-nkpsk0-x25519-chachapoly-sha256-v1";
const NOISE_NAME_MLKEM768_NKPSK0: &str = "Noise_NKpsk0_25519_ChaChaPoly_SHA256";

/// 主機支援的 suite，依主機偏好排序(協商時取第一個 app 也列出的)。
const SUPPORTED_SUITES: [&str; 1] = [SUITE_MLKEM768_NKPSK0];

/// 明文回給 app 的錯誤碼。握手失敗一律是同一個通用碼，不洩漏哪一步失敗(ML-KEM 是隱式拒絕，解封裝失敗只會讓 Noise 失敗)。
pub const ERROR_INVALID_HELLO: &str = "relay_invalid_hello";
pub const ERROR_UNSUPPORTED_VERSION: &str = "relay_unsupported_version";
pub const ERROR_UNSUPPORTED_SUITE: &str = "relay_unsupported_suite";
pub const ERROR_HANDSHAKE_FAILED: &str = "relay_handshake_failed";
pub const ERROR_DEVICE_LIMIT: &str = "relay_device_limit";
/// 這條連線的待處理資料塞滿(主機處理不及),主機丟掉它;app 收到這個就該關掉 WebSocket 連線重連。
pub const ERROR_OVERLOADED: &str = "relay_overloaded";

/// 第一則明文的上限與 suites 列表的限制(防止被塞大量資料)。ML-KEM-768 公鑰 1184 bytes，base64 約 1580 字元。
const MAXIMUM_HELLO_BYTES: usize = 8192;
const MAXIMUM_OFFERED_SUITES: usize = 16;
const MAXIMUM_SUITE_BYTES: usize = 96;

/// 一則 Noise 訊息最多 65535 bytes，其中 16 bytes 是認證標籤，再扣掉 1 byte 的種類。
const MAXIMUM_FRAGMENT_BYTES: usize = 65535 - 16 - 1;
/// 重組後單則訊息的上限，與 app 的 WebSocket 相同(64 MiB)。
const MAXIMUM_MESSAGE_BYTES: usize = 64 << 20;
const MAXIMUM_AUTH_BYTES: usize = 1024;
const PROLOGUE_PREFIX: &[u8] = b"purrdr-relay-prologue-v1\0";
const FRAME_QUEUE: usize = 32;

/// 協商與握手用到的亂數(正式版每次都是新的;測試向量固定它們)。
#[derive(Clone)]
pub struct Randomness {
    /// ML-KEM 封裝用的 32 bytes(FIPS 203 的 m)。
    pub kem_message: [u8; 32],
    /// Noise 的臨時私鑰;None 由 snow 自己產生。
    pub noise_ephemeral: Option<[u8; 32]>,
}

impl Randomness {
    pub fn fresh() -> io::Result<Self> {
        let mut kem_message = [0u8; 32];
        getrandom::fill(&mut kem_message).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Randomness {
            kem_message,
            noise_ephemeral: None,
        })
    }
}

/// 協商失敗:要回給 app 的錯誤碼與明文回覆。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub code: &'static str,
    pub reply: Vec<u8>,
}

/// 錯誤的明文回覆:`{"v":1,"error":{"code","message"}}`，suite 不認得時多帶主機支援的列表。
pub fn error_reply(code: &'static str, message: &str) -> Vec<u8> {
    let mut error = json!({ "code": code, "message": message });
    if code == ERROR_UNSUPPORTED_SUITE {
        error["supported"] = json!(SUPPORTED_SUITES);
    }
    json!({ "v": VERSION, "error": error }).to_string().into_bytes()
}

fn reject(code: &'static str, message: &str) -> Rejection {
    Rejection {
        code,
        reply: error_reply(code, message),
    }
}

#[derive(Deserialize)]
struct VersionOnly {
    v: u64,
}

#[derive(Deserialize)]
struct Hello {
    suites: Vec<String>,
    kem_public_key: String,
}

/// Suite id 對應的 Noise 協定名稱;不認得的 suite 回 None。
pub fn protocol_name(suite: &str) -> Option<&'static str> {
    (suite == SUITE_MLKEM768_NKPSK0).then_some(NOISE_NAME_MLKEM768_NKPSK0)
}

/// prologue 的編碼(app 端要算出一模一樣的位元組):前綴 ∥ 版本 ∥ suites 個數 ∥ 每個 suite ∥ 選定 suite ∥ kem 公鑰 ∥ kem 密文,
/// 數字一律 u32 大端，每個變長欄位前面接 u32 大端長度(避免串接歧義)。suites 是 app 送出的原樣(順序、重複都不變)。
pub fn prologue(version: u32, offered: &[String], selected: &str, kem_public_key: &[u8], kem_ciphertext: &[u8]) -> Vec<u8> {
    fn field(bytes: &mut Vec<u8>, content: &[u8]) {
        bytes.extend_from_slice(&u32::try_from(content.len()).unwrap_or(u32::MAX).to_be_bytes());
        bytes.extend_from_slice(content);
    }
    let mut bytes = PROLOGUE_PREFIX.to_vec();
    bytes.extend_from_slice(&version.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(offered.len()).unwrap_or(u32::MAX).to_be_bytes());
    for suite in offered {
        field(&mut bytes, suite.as_bytes());
    }
    field(&mut bytes, selected.as_bytes());
    field(&mut bytes, kem_public_key);
    field(&mut bytes, kem_ciphertext);
    bytes
}

/// 協商完成、等 app 的 Noise 第一則訊息。
pub struct Pending {
    prologue: Vec<u8>,
    psk: [u8; 32],
    suite: &'static str,
    ephemeral: Option<[u8; 32]>,
}

/// 處理 app 的第一則明文:成功回等待 Noise 的狀態與要回的明文。
pub fn accept_hello(first_message: &[u8], randomness: &Randomness) -> Result<(Pending, Vec<u8>), Rejection> {
    if first_message.len() > MAXIMUM_HELLO_BYTES {
        return Err(reject(ERROR_INVALID_HELLO, "hello is too large"));
    }
    let invalid = || reject(ERROR_INVALID_HELLO, "hello must be {\"v\", \"suites\", \"kem_public_key\"}");
    let version: VersionOnly = serde_json::from_slice(first_message).map_err(|_| invalid())?;
    if version.v != u64::from(VERSION) {
        return Err(reject(ERROR_UNSUPPORTED_VERSION, "unsupported negotiation version"));
    }
    let hello: Hello = serde_json::from_slice(first_message).map_err(|_| invalid())?;
    if hello.suites.len() > MAXIMUM_OFFERED_SUITES || hello.suites.iter().any(|suite| suite.len() > MAXIMUM_SUITE_BYTES) {
        return Err(reject(ERROR_INVALID_HELLO, "too many or too long suites"));
    }
    // 降級防護:沒有共同的 suite 就是錯誤，不退回(app 支援的 suite 都沒有後量子時也一樣)。
    let suite = *SUPPORTED_SUITES
        .iter()
        .find(|supported| hello.suites.iter().any(|offered| offered == *supported))
        .ok_or_else(|| reject(ERROR_UNSUPPORTED_SUITE, "none of the offered suites is supported"))?;
    let public_key = BASE64.decode(&hello.kem_public_key).map_err(|_| invalid())?;
    let encoded = Key::<EncapsulationKey>::try_from(public_key.as_slice()).map_err(|_| invalid())?;
    let encapsulation_key = EncapsulationKey::new(&encoded).map_err(|_| invalid())?;
    let message: Array<u8, U32> = randomness.kem_message.into();
    let (ciphertext, shared) = encapsulation_key.encapsulate_deterministic(&message);
    let mut psk = [0u8; 32];
    psk.copy_from_slice(shared.as_ref());
    // 欄位順序固定(v、suite、kem_ciphertext):不靠 serde_json 的 map 排序，測試向量的明文不隨 feature 統一而變。
    let reply = format!(
        r#"{{"v":{VERSION},"suite":"{suite}","kem_ciphertext":"{}"}}"#,
        BASE64.encode(ciphertext.as_slice())
    )
    .into_bytes();
    Ok((
        Pending {
            prologue: prologue(VERSION, &hello.suites, suite, encapsulation_key.to_bytes().as_ref(), ciphertext.as_slice()),
            psk,
            suite,
            ephemeral: randomness.noise_ephemeral,
        },
        reply,
    ))
}

/// 握手失敗(prologue 不符、PSK 不符、金鑰不對、訊息被改動或格式不對);對外一律是同一個通用碼。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeFailed;

impl Pending {
    pub fn suite(&self) -> &'static str {
        self.suite
    }

    /// 處理 app 的 Noise 第一則(`-> psk, e, es`)，回第二則(`<- e, ee`)與傳輸模式。靜態金鑰是主機身分金鑰。
    pub fn respond(self, static_secret: &[u8; 32], message: &[u8]) -> Result<(Vec<u8>, SecureChannel), HandshakeFailed> {
        let name = protocol_name(self.suite).ok_or(HandshakeFailed)?;
        let params: NoiseParams = name.parse().map_err(|_| HandshakeFailed)?;
        let mut builder = Builder::new(params)
            .local_private_key(static_secret)
            .map_err(|_| HandshakeFailed)?
            .psk(0, &self.psk)
            .map_err(|_| HandshakeFailed)?
            .prologue(&self.prologue)
            .map_err(|_| HandshakeFailed)?;
        if let Some(ephemeral) = &self.ephemeral {
            builder = builder.fixed_ephemeral_key_for_testing_only(ephemeral);
        }
        let mut handshake = builder.build_responder().map_err(|_| HandshakeFailed)?;
        let mut payload = [0u8; 256];
        handshake.read_message(message, &mut payload).map_err(|_| HandshakeFailed)?;
        let mut reply = [0u8; 256];
        let length = handshake.write_message(&[], &mut reply).map_err(|_| HandshakeFailed)?;
        let transport = handshake.into_transport_mode().map_err(|_| HandshakeFailed)?;
        Ok((
            reply[..length].to_vec(),
            SecureChannel {
                transport,
                partial: Vec::new(),
            },
        ))
    }
}

/// 傳輸模式下的一個邏輯訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// 主機服務協定的一則 JSON 文字訊息。
    Text(String),
    Ping,
    Pong,
    Close {
        code: u16,
        reason: String,
    },
    /// app 連上後第一個加密訊息:裝置權杖(等同 WebSocket 的 `Authorization: Bearer`)。
    Auth(String),
}

const KIND_TEXT_PART: u8 = 0;
const KIND_TEXT_END: u8 = 1;
const KIND_PING: u8 = 2;
const KIND_PONG: u8 = 3;
const KIND_CLOSE: u8 = 4;
const KIND_AUTH: u8 = 5;

/// 完成握手的加密通道(每個方向各自的計數器在 snow 裡;訊息順序錯亂或遺失就解不開)。
pub struct SecureChannel {
    transport: TransportState,
    /// 還沒收到最後一段的文字訊息。
    partial: Vec<u8>,
}

impl std::fmt::Debug for SecureChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SecureChannel").finish_non_exhaustive()
    }
}

fn tagged(kind: u8, content: &[u8]) -> Vec<u8> {
    let mut plaintext = Vec::with_capacity(content.len() + 1);
    plaintext.push(kind);
    plaintext.extend_from_slice(content);
    plaintext
}

/// 最多 `limit` bytes，不切斷字元。
fn truncated(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl SecureChannel {
    /// 把一個訊息加密成一到多則密文(文字超過一段就切段)。
    pub fn seal(&mut self, frame: &Frame) -> Result<Vec<Vec<u8>>, HandshakeFailed> {
        let plaintexts: Vec<Vec<u8>> = match frame {
            Frame::Text(text) => {
                let mut chunks: Vec<&[u8]> = text.as_bytes().chunks(MAXIMUM_FRAGMENT_BYTES).collect();
                if chunks.is_empty() {
                    chunks.push(&[]);
                }
                let last = chunks.len() - 1;
                chunks
                    .into_iter()
                    .enumerate()
                    .map(|(index, chunk)| tagged(if index == last { KIND_TEXT_END } else { KIND_TEXT_PART }, chunk))
                    .collect()
            }
            Frame::Ping => vec![tagged(KIND_PING, &[])],
            Frame::Pong => vec![tagged(KIND_PONG, &[])],
            Frame::Close { code, reason } => {
                let mut content = code.to_be_bytes().to_vec();
                content.extend_from_slice(truncated(reason, 123).as_bytes());
                vec![tagged(KIND_CLOSE, &content)]
            }
            Frame::Auth(token) => vec![tagged(KIND_AUTH, token.as_bytes())],
        };
        plaintexts
            .iter()
            .map(|plaintext| {
                let mut ciphertext = vec![0u8; plaintext.len() + 16];
                let length = self.transport.write_message(plaintext, &mut ciphertext).map_err(|_| HandshakeFailed)?;
                ciphertext.truncate(length);
                Ok(ciphertext)
            })
            .collect()
    }

    /// 解一則密文;文字訊息還沒收完最後一段時回 None。
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Option<Frame>, HandshakeFailed> {
        let mut plaintext = vec![0u8; ciphertext.len()];
        let length = self.transport.read_message(ciphertext, &mut plaintext).map_err(|_| HandshakeFailed)?;
        let (kind, content) = plaintext[..length].split_first().ok_or(HandshakeFailed)?;
        match *kind {
            KIND_TEXT_PART | KIND_TEXT_END => {
                if self.partial.len() + content.len() > MAXIMUM_MESSAGE_BYTES {
                    return Err(HandshakeFailed);
                }
                self.partial.extend_from_slice(content);
                if *kind == KIND_TEXT_PART {
                    return Ok(None);
                }
                let text = String::from_utf8(std::mem::take(&mut self.partial)).map_err(|_| HandshakeFailed)?;
                Ok(Some(Frame::Text(text)))
            }
            KIND_PING => Ok(Some(Frame::Ping)),
            KIND_PONG => Ok(Some(Frame::Pong)),
            KIND_CLOSE => {
                let (code, reason) = content.split_first_chunk::<2>().ok_or(HandshakeFailed)?;
                Ok(Some(Frame::Close {
                    code: u16::from_be_bytes(*code),
                    reason: String::from_utf8_lossy(reason).into_owned(),
                }))
            }
            KIND_AUTH if content.len() <= MAXIMUM_AUTH_BYTES => Ok(Some(Frame::Auth(String::from_utf8(content.to_vec()).map_err(|_| HandshakeFailed)?))),
            _ => Err(HandshakeFailed),
        }
    }
}

/// 正式的握手層:以主機身分金鑰當 Noise 靜態金鑰。
pub fn handshake(static_secret: [u8; 32]) -> Handshake {
    Arc::new(move |bytes: ByteChannel| Box::pin(run(bytes, static_secret)))
}

async fn run(mut bytes: ByteChannel, static_secret: [u8; 32]) -> Option<(Channel, Option<String>)> {
    let first = bytes.incoming.recv().await?;
    let randomness = Randomness::fresh().ok()?;
    let (pending, reply) = match accept_hello(&first, &randomness) {
        Ok(accepted) => accepted,
        Err(rejection) => {
            let _ = bytes.outgoing.send(rejection.reply).await;
            return None;
        }
    };
    bytes.outgoing.send(reply).await.ok()?;
    let noise_first = bytes.incoming.recv().await?;
    let Ok((reply, mut secure)) = pending.respond(&static_secret, &noise_first) else {
        let _ = bytes.outgoing.send(error_reply(ERROR_HANDSHAKE_FAILED, "handshake failed")).await;
        return None;
    };
    bytes.outgoing.send(reply).await.ok()?;
    // 加密通道裡的第一個訊息必須是裝置權杖;一直沒送就由外層逾時結束。
    let token = loop {
        match secure.open(&bytes.incoming.recv().await?).ok()? {
            Some(Frame::Auth(token)) => break token,
            Some(Frame::Ping | Frame::Pong) | None => {}
            Some(_) => return None,
        }
    };
    let ByteChannel { incoming, outgoing } = bytes;
    let secure = Arc::new(Mutex::new(secure));
    let (frames_in, frame_queue) = mpsc::channel::<InboundFrame>(FRAME_QUEUE);
    // 所有要加密送出的訊息(處理端的回覆與對 ping 的 pong)走同一個佇列、由同一個 task 依序加密並送出:
    // Noise 的計數器要求密文的送出順序與加密順序一致。
    let (frames_out, outbound_queue) = mpsc::channel::<Frame>(FRAME_QUEUE);
    // 收與送各自一個 task:送出段塞住時，收的那邊仍能把訊息交給處理端，不會互相卡死。通道被丟掉時 task 一併結束。
    let mut pumps = JoinSet::new();
    pumps.spawn(read_pump(incoming, secure.clone(), frames_in, frames_out.clone()));
    pumps.spawn(write_pump(outbound_queue, secure, outgoing));
    let channel = Channel {
        incoming: Box::pin(stream::unfold(frame_queue, |mut queue| async move {
            queue.recv().await.map(|frame| (frame, queue))
        })),
        outgoing: Box::pin(sink::unfold((frames_out, pumps), |(queue, pumps), frame: OutboundFrame| async move {
            let frame = match frame {
                OutboundFrame::Text(text) => Frame::Text(text),
                OutboundFrame::Ping => Frame::Ping,
                OutboundFrame::Close { code, reason } => Frame::Close { code, reason },
            };
            queue.send(frame).await.map_err(|_| ChannelClosed)?;
            Ok::<_, ChannelClosed>((queue, pumps))
        })),
    };
    Some((channel, Some(token)))
}

async fn read_pump(
    mut incoming: mpsc::Receiver<Vec<u8>>,
    secure: Arc<Mutex<SecureChannel>>,
    frames_in: mpsc::Sender<InboundFrame>,
    replies: mpsc::Sender<Frame>,
) {
    while let Some(ciphertext) = incoming.recv().await {
        let opened = secure.lock().expect("未中毒").open(&ciphertext);
        let delivered = match opened {
            Ok(Some(Frame::Text(text))) => frames_in.send(InboundFrame::Text(text)).await.is_ok(),
            Ok(Some(Frame::Ping)) => replies.send(Frame::Pong).await.is_ok() && frames_in.send(InboundFrame::Control).await.is_ok(),
            Ok(Some(Frame::Pong)) => frames_in.send(InboundFrame::Control).await.is_ok(),
            Ok(Some(Frame::Close { .. })) => {
                let _ = frames_in.send(InboundFrame::Close).await;
                false
            }
            // 沒收完的文字分段:等下一段。
            Ok(None) => true,
            // 解不開、順序錯亂或格式不對:這條連線結束。重複的認證訊息也視為格式不對。
            Ok(Some(Frame::Auth(_))) | Err(_) => false,
        };
        if !delivered {
            break;
        }
    }
}

async fn write_pump(mut outbound: mpsc::Receiver<Frame>, secure: Arc<Mutex<SecureChannel>>, to_relay: mpsc::Sender<Vec<u8>>) {
    while let Some(frame) = outbound.recv().await {
        let closing = matches!(frame, Frame::Close { .. });
        let sealed = secure.lock().expect("未中毒").seal(&frame);
        let Ok(messages) = sealed else { return };
        for message in messages {
            if to_relay.send(message).await.is_err() {
                return;
            }
        }
        if closing {
            return;
        }
    }
}

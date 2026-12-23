//! 中繼通道傳輸模式的明文框(ADR-0027、ADR-0029、ADR-0030):`[種類 1 byte][內容]` 的種類編號、邏輯訊息 `Frame`、
//! 編碼 `encode` 與解碼加文字分段重組 `FrameDecoder`。與 Noise 加解密、握手無關,測試向量與 iOS 端對拍就用這裡。

use super::negotiation::HandshakeFailed;
use super::pairing_wire::{self, DecodeError, FailureReason, PairingRequest, PairingReveal, PairingStatus};
use super::resume::{self, RequestError, ResumeRequest};

/// 一則 Noise 訊息最多 65535 bytes，其中 16 bytes 是認證標籤，再扣掉 1 byte 的種類。
const MAXIMUM_FRAGMENT_BYTES: usize = 65535 - 16 - 1;
/// 重組後單則訊息的上限，與 app 的 WebSocket 相同(64 MiB)。
const MAXIMUM_MESSAGE_BYTES: usize = 64 << 20;
const MAXIMUM_AUTH_BYTES: usize = 1024;
/// 接回請求(種類 6)的內容上限(JSON 約 100 bytes)。
const MAXIMUM_RESUME_BYTES: usize = 256;
/// 傳輸模式下的一個邏輯訊息。`Debug` 不印權杖與訊息內容(只印長度),不能有機會進 log。
#[derive(Clone, PartialEq, Eq)]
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
    /// 種類 6:app 的接回請求(ADR-0029),緊接在裝置權杖之後。
    Resume(ResumeRequest),
    /// 種類 6,但接回協定的版本不認得:要回 `relay_unsupported_version`。
    ResumeUnsupported,
    /// 種類 7:主機的接回回覆(內容是 JSON 原文,見 `resume::reply_json`)。
    ResumeReply(Vec<u8>),
    /// 種類 8／9:有序號的文字訊息(已重組);同一則訊息的每一段帶同一個序號。
    Sequenced {
        seq: u64,
        text: String,
    },
    /// 種類 10:累積 ack,我連續收到第幾號。
    Ack(u64),
    /// 種類 11:app 的配對請求(ADR-0030),取代種類 5 的裝置權杖,是握手後的第一個加密訊息。
    PairingRequest(PairingRequest),
    /// 種類 11 或 13,但版本不認得或格式錯誤:要回 `failed` 的配對狀態(`unsupported_version`／`invalid_message`)。
    PairingRequestInvalid(FailureReason),
    /// 種類 12:主機的配對狀態。app 不該送;收到時照「配對狀態下的其他訊息」拒絕。
    PairingStatus(PairingStatus),
    /// 種類 13:app 揭露承諾過的亂數(ADR-0043),只在主機回了自己的亂數之後送一次。
    PairingReveal(PairingReveal),
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Frame::Text(text) => write!(formatter, "Text({} bytes)", text.len()),
            Frame::Ping => formatter.write_str("Ping"),
            Frame::Pong => formatter.write_str("Pong"),
            Frame::Close { code, reason } => formatter.debug_struct("Close").field("code", code).field("reason", reason).finish(),
            Frame::Auth(_) => formatter.write_str("Auth(..)"),
            Frame::Resume(request) => formatter.debug_tuple("Resume").field(request).finish(),
            Frame::ResumeUnsupported => formatter.write_str("ResumeUnsupported"),
            Frame::ResumeReply(content) => write!(formatter, "ResumeReply({} bytes)", content.len()),
            Frame::Sequenced { seq, text } => write!(formatter, "Sequenced {{ seq: {seq}, {} bytes }}", text.len()),
            Frame::Ack(through) => formatter.debug_tuple("Ack").field(through).finish(),
            Frame::PairingRequest(request) => formatter.debug_tuple("PairingRequest").field(request).finish(),
            Frame::PairingRequestInvalid(reason) => formatter.debug_tuple("PairingRequestInvalid").field(reason).finish(),
            Frame::PairingStatus(status) => formatter.debug_tuple("PairingStatus").field(status).finish(),
            Frame::PairingReveal(reveal) => formatter.debug_tuple("PairingReveal").field(reveal).finish(),
        }
    }
}

const KIND_TEXT_PART: u8 = 0;
const KIND_TEXT_END: u8 = 1;
const KIND_PING: u8 = 2;
const KIND_PONG: u8 = 3;
const KIND_CLOSE: u8 = 4;
const KIND_AUTH: u8 = 5;
const KIND_RESUME: u8 = 6;
const KIND_RESUME_REPLY: u8 = 7;
const KIND_SEQ_PART: u8 = 8;
const KIND_SEQ_END: u8 = 9;
const KIND_ACK: u8 = 10;
/// 配對請求(app → 主機,ADR-0030),取代種類 5 的裝置權杖。內容的編解碼在 `pairing_wire`,種類編號與其他種類集中在這裡。
pub(crate) const KIND_PAIRING_REQUEST: u8 = 11;
/// 配對狀態(主機 → app)。
pub(crate) const KIND_PAIRING_STATUS: u8 = 12;
/// 揭露(app → 主機,ADR-0043)。
pub(crate) const KIND_PAIRING_REVEAL: u8 = 13;
/// 配對訊息(種類 11 到 13)的內容上限(JSON 約 100 bytes;裝置名稱另有長度限制)。
const MAXIMUM_PAIRING_REQUEST_BYTES: usize = 2048;
/// 有序號的文字框,內容前面接 8 bytes 大端序號。
const SEQUENCE_BYTES: usize = 8;

/// 傳輸模式明文框(`[種類 1 byte][內容]`)的解碼與文字分段重組;與 Noise 加解密無關,測試向量與 iOS 端對拍就用它。
#[derive(Default)]
pub struct FrameDecoder {
    /// 還沒收到最後一段的文字訊息。
    partial: Vec<u8>,
    /// 收到一半的是有序號的訊息時,它的序號(同一則訊息每一段序號相同)。
    partial_seq: Option<u64>,
}

impl std::fmt::Debug for FrameDecoder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FrameDecoder").finish_non_exhaustive()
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

impl FrameDecoder {
    /// 解一則明文框;文字訊息還沒收完最後一段時回 None。
    pub fn decode(&mut self, plaintext: &[u8]) -> Result<Option<Frame>, HandshakeFailed> {
        let (kind, content) = plaintext.split_first().ok_or(HandshakeFailed)?;
        match *kind {
            KIND_TEXT_PART | KIND_TEXT_END => {
                if self.partial_seq.is_some() || self.partial.len() + content.len() > MAXIMUM_MESSAGE_BYTES {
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
            KIND_RESUME if content.len() <= MAXIMUM_RESUME_BYTES => match ResumeRequest::parse(content) {
                Ok(request) => Ok(Some(Frame::Resume(request))),
                Err(RequestError::UnsupportedVersion) => Ok(Some(Frame::ResumeUnsupported)),
                Err(RequestError::Invalid) => Err(HandshakeFailed),
            },
            KIND_RESUME_REPLY if content.len() <= MAXIMUM_RESUME_BYTES => Ok(Some(Frame::ResumeReply(content.to_vec()))),
            KIND_SEQ_PART | KIND_SEQ_END => {
                let (seq, fragment) = content.split_first_chunk::<SEQUENCE_BYTES>().ok_or(HandshakeFailed)?;
                let seq = u64::from_be_bytes(*seq);
                // 一則訊息的每一段序號相同;收到一半又換序號、或和無序號的文字混在一起都是格式錯誤。
                if self.partial_seq.is_some_and(|partial| partial != seq)
                    || (self.partial_seq.is_none() && !self.partial.is_empty())
                    || self.partial.len() + fragment.len() > MAXIMUM_MESSAGE_BYTES
                {
                    return Err(HandshakeFailed);
                }
                self.partial.extend_from_slice(fragment);
                if *kind == KIND_SEQ_PART {
                    self.partial_seq = Some(seq);
                    return Ok(None);
                }
                self.partial_seq = None;
                let text = String::from_utf8(std::mem::take(&mut self.partial)).map_err(|_| HandshakeFailed)?;
                Ok(Some(Frame::Sequenced { seq, text }))
            }
            KIND_ACK => {
                let through = content.try_into().map(u64::from_be_bytes).map_err(|_| HandshakeFailed)?;
                Ok(Some(Frame::Ack(through)))
            }
            // 太長的配對訊息不是握手失敗(不靜默斷線):交給上層回 failed/invalid_message。
            KIND_PAIRING_REQUEST | KIND_PAIRING_STATUS | KIND_PAIRING_REVEAL if content.len() > MAXIMUM_PAIRING_REQUEST_BYTES => {
                Ok(Some(Frame::PairingRequestInvalid(FailureReason::InvalidMessage)))
            }
            KIND_PAIRING_REQUEST => Ok(Some(match pairing_wire::decode_request(plaintext) {
                Ok(request) => Frame::PairingRequest(request),
                Err(DecodeError::UnsupportedVersion) => Frame::PairingRequestInvalid(FailureReason::UnsupportedVersion),
                Err(_) => Frame::PairingRequestInvalid(FailureReason::InvalidMessage),
            })),
            KIND_PAIRING_STATUS => Ok(Some(match pairing_wire::decode_status(plaintext) {
                Ok(status) => Frame::PairingStatus(status),
                Err(_) => Frame::PairingRequestInvalid(FailureReason::InvalidMessage),
            })),
            KIND_PAIRING_REVEAL => Ok(Some(match pairing_wire::decode_reveal(plaintext) {
                Ok(reveal) => Frame::PairingReveal(reveal),
                Err(DecodeError::UnsupportedVersion) => Frame::PairingRequestInvalid(FailureReason::UnsupportedVersion),
                Err(_) => Frame::PairingRequestInvalid(FailureReason::InvalidMessage),
            })),
            _ => Err(HandshakeFailed),
        }
    }
}

/// 把一個訊息編成一到多則傳輸模式明文框(文字超過一段就切段);加密之前的位元組。
pub fn encode(frame: &Frame) -> Vec<Vec<u8>> {
    match frame {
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
        Frame::Resume(request) => vec![tagged(KIND_RESUME, &request.to_json())],
        Frame::ResumeUnsupported => vec![tagged(KIND_RESUME_REPLY, &resume::unsupported_version_reply())],
        Frame::ResumeReply(content) => vec![tagged(KIND_RESUME_REPLY, content)],
        Frame::Sequenced { seq, text } => {
            let mut chunks: Vec<&[u8]> = text.as_bytes().chunks(MAXIMUM_FRAGMENT_BYTES - SEQUENCE_BYTES).collect();
            if chunks.is_empty() {
                chunks.push(&[]);
            }
            let last = chunks.len() - 1;
            chunks
                .into_iter()
                .enumerate()
                .map(|(index, chunk)| {
                    let mut content = seq.to_be_bytes().to_vec();
                    content.extend_from_slice(chunk);
                    tagged(if index == last { KIND_SEQ_END } else { KIND_SEQ_PART }, &content)
                })
                .collect()
        }
        Frame::Ack(through) => vec![tagged(KIND_ACK, &through.to_be_bytes())],
        Frame::PairingRequest(request) => vec![pairing_wire::encode_request(request)],
        Frame::PairingRequestInvalid(reason) => vec![pairing_wire::encode_status(&PairingStatus::Failed {
            reason: *reason,
            retry_after_ms: None,
        })],
        Frame::PairingStatus(status) => vec![pairing_wire::encode_status(status)],
        Frame::PairingReveal(reveal) => vec![pairing_wire::encode_reveal(reveal)],
    }
}

//! 經中繼連到主機並完成握手的一條連線;配對與日常連線共用。

use std::time::Duration;

use purrdr_relay_wire::frame::Frame;
use purrdr_relay_wire::pairing_code::HandshakeHash;
use serde::Deserialize;
use tokio::time::timeout;

use crate::connector::{Connector, Dial, Incoming, Wire, dial};
use crate::error::Error;
use crate::handshake::{ClientHello, HandshakeError, SecureChannel};
use crate::resume::Loss;

/// 等最後的訊息與關閉通知送出去的上限。
const LEAVE_TIMEOUT: Duration = Duration::from_secs(3);

/// 中繼服務的通知;認不得的忽略。
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Notice {
    Peer {
        state: PeerState,
    },
    Dropped,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum PeerState {
    Up,
    Down,
}

enum FromRelay {
    HostUp,
    Data(Vec<u8>),
}

/// 主機上線,或主機送來的下一筆資料;主機離線與斷線是失敗。可以被取消。
async fn next(wire: &mut Wire) -> Result<FromRelay, Loss> {
    loop {
        match wire.incoming.recv().await {
            Some(Incoming::Binary(bytes)) => return Ok(FromRelay::Data(bytes)),
            Some(Incoming::Text(text)) => match serde_json::from_str(&text) {
                Ok(Notice::Peer { state: PeerState::Up }) => return Ok(FromRelay::HostUp),
                Ok(Notice::Peer { state: PeerState::Down } | Notice::Dropped) => return Err(Loss::Dropped(Error::HostOffline)),
                Ok(Notice::Other) | Err(_) => {}
            },
            Some(Incoming::Ping) => {}
            Some(Incoming::Closed(code)) => return Err(Loss::relay_closed(code)),
            None => return Err(Loss::DROPPED),
        }
    }
}

/// 主機送來的下一筆資料。主機重新連上也是失敗。
async fn data(wire: &mut Wire) -> Result<Vec<u8>, Loss> {
    match next(wire).await? {
        FromRelay::Data(bytes) => Ok(bytes),
        FromRelay::HostUp => Err(Loss::DROPPED),
    }
}

async fn send(wire: &Wire, message: Vec<u8>) -> Result<(), Loss> {
    wire.outgoing.send(message).await.map_err(|_| Loss::DROPPED)
}

/// 握手完成的連線。
pub(crate) struct SecureWire {
    wire: Wire,
    channel: SecureChannel,
    /// 送出去而主機還沒回的 ping。
    unanswered: usize,
}

impl SecureWire {
    /// 連上中繼,等主機在線,再握手並核對主機指紋。
    pub(crate) async fn connect(connector: &dyn Connector, target: Dial, host_fingerprint: &str) -> Result<Self, Loss> {
        let mut wire = dial(connector, target).await.map_err(Loss::not_admitted)?;
        let FromRelay::HostUp = next(&mut wire).await? else {
            return Err(Loss::DROPPED);
        };
        let hello = ClientHello::new()?;
        send(&wire, hello.message()).await?;
        let reply = data(&mut wire).await?;
        let (waiting, message) = hello.answer(&reply, host_fingerprint)?;
        send(&wire, message).await?;
        let channel = waiting.finish(&data(&mut wire).await?)?;
        Ok(SecureWire { wire, channel, unanswered: 0 })
    }

    pub(crate) fn handshake_hash(&self) -> &HandshakeHash {
        self.channel.handshake_hash()
    }

    /// 不可放進會被取消的 `select!`。
    pub(crate) async fn send(&mut self, frame: &Frame) -> Result<(), Loss> {
        let messages = self.channel.seal(frame)?;
        if self.hand_over(messages).await {
            Ok(())
        } else {
            Err(Loss::of_broken(&mut self.wire))
        }
    }

    /// 同 `send`,但送不出去時不丟掉主機已經送來的:回 `false`,原因由 `receive` 收完之後說。
    pub(crate) async fn try_send(&mut self, frame: &Frame) -> bool {
        let Ok(messages) = self.channel.seal(frame) else {
            return false;
        };
        let sent = self.hand_over(messages).await;
        if sent && *frame == Frame::Ping {
            self.unanswered += 1;
        }
        sent
    }

    /// 以 `try_send` 送的 ping 主機都回了。
    pub(crate) fn has_answered(&self) -> bool {
        self.unanswered == 0
    }

    async fn hand_over(&mut self, messages: Vec<Vec<u8>>) -> bool {
        for message in messages {
            if send(&self.wire, message).await.is_err() {
                return false;
            }
        }
        true
    }

    /// 主機送來的下一個框;文字訊息還沒收完最後一段時是 `None`。可以被取消。
    pub(crate) async fn receive(&mut self) -> Result<Option<Frame>, Loss> {
        let message = data(&mut self.wire).await?;
        let frame = self.channel.open(&message)?;
        if frame == Some(Frame::Pong) {
            self.unanswered = self.unanswered.saturating_sub(1);
        }
        Ok(frame)
    }

    /// 放掉連線,並等已交出的訊息與關閉通知送出去。
    pub(crate) async fn leave(self) {
        let Wire { mut incoming, outgoing } = self.wire;
        drop(outgoing);
        let _ = timeout(LEAVE_TIMEOUT, async { while incoming.recv().await.is_some() {} }).await;
    }
}

impl From<HandshakeError> for Loss {
    fn from(error: HandshakeError) -> Self {
        Loss::from(match error {
            HandshakeError::FingerprintMismatch => Error::HostMismatch,
            HandshakeError::VersionUnsupported => Error::VersionUnsupported,
            HandshakeError::DeviceLimit => Error::DeviceLimit,
            HandshakeError::Overloaded => Error::HostBusy,
            HandshakeError::Failed => Error::ConnectionFailed,
        })
    }
}

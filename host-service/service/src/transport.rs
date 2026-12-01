//! 協定的傳輸通道：連線處理只看收送的 frame,WebSocket 與記憶體各由一個 adapter 接上。

use std::pin::Pin;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::{Sink, SinkExt, Stream, StreamExt, future, sink, stream};
use tokio::sync::mpsc;

/// 從 app 收到的 frame。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundFrame {
    Text(String),
    Binary,
    Close,
    /// ping／pong 等控制 frame:只代表 app 還在。
    Control,
}

/// 要送給 app 的 frame。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundFrame {
    Text(String),
    Ping,
    Close { code: u16, reason: String },
}

/// 記憶體通道每個方向的容量。
pub(crate) const MEMORY_CHANNEL_CAPACITY: usize = 32;

/// 通道已關閉，送不出去。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelClosed;

pub(crate) type Incoming = Pin<Box<dyn Stream<Item = InboundFrame> + Send>>;
pub(crate) type Outgoing = Pin<Box<dyn Sink<OutboundFrame, Error = ChannelClosed> + Send>>;

/// 一條連線的收送兩端;收端結束代表連線已斷。
pub(crate) struct Channel {
    pub incoming: Incoming,
    pub outgoing: Outgoing,
}

/// WebSocket adapter:讀到錯誤即視為斷線。
pub(crate) fn websocket(socket: WebSocket) -> Channel {
    let (socket_sink, socket_stream) = socket.split();
    let incoming = stream::unfold(socket_stream, |mut socket_stream| async move {
        match socket_stream.next().await {
            Some(Ok(message)) => Some((inbound_from_message(message), socket_stream)),
            _ => None,
        }
    });
    let outgoing = socket_sink
        .with(|frame: OutboundFrame| future::ready(Ok::<_, axum::Error>(message_from_outbound(frame))))
        .sink_map_err(|_| ChannelClosed);
    Channel {
        incoming: Box::pin(incoming),
        outgoing: Box::pin(outgoing),
    }
}

fn inbound_from_message(message: Message) -> InboundFrame {
    match message {
        Message::Text(text) => InboundFrame::Text(text.to_string()),
        Message::Binary(_) => InboundFrame::Binary,
        Message::Close(_) => InboundFrame::Close,
        Message::Ping(_) | Message::Pong(_) => InboundFrame::Control,
    }
}

fn message_from_outbound(frame: OutboundFrame) -> Message {
    match frame {
        OutboundFrame::Text(text) => Message::Text(text.into()),
        OutboundFrame::Ping => Message::Ping(Default::default()),
        OutboundFrame::Close { code, reason } => Message::Close(Some(CloseFrame { code, reason: reason.into() })),
    }
}

/// 記憶體 adapter:兩個方向各 `capacity` 則;服務端送的 ping 由 adapter 代回 pong。
pub(crate) fn memory(capacity: usize) -> (Channel, MemoryPeer) {
    let (to_service, from_peer) = mpsc::channel(capacity);
    let (to_peer, from_service) = mpsc::channel(capacity);
    let pong_sender = to_service.downgrade();
    let incoming = stream::unfold(from_peer, |mut from_peer| async move { from_peer.recv().await.map(|frame| (frame, from_peer)) });
    let outgoing = sink::unfold((to_peer, pong_sender), |(to_peer, pong_sender), frame: OutboundFrame| async move {
        if frame == OutboundFrame::Ping {
            // peer 放掉後不再代回，收端才會結束。
            if let Some(pong) = pong_sender.upgrade() {
                let _ = pong.try_send(InboundFrame::Control);
            }
        } else {
            to_peer.send(frame).await.map_err(|_| ChannelClosed)?;
        }
        Ok((to_peer, pong_sender))
    });
    let channel = Channel {
        incoming: Box::pin(incoming),
        outgoing: Box::pin(outgoing),
    };
    (channel, MemoryPeer { to_service, from_service })
}

/// 記憶體通道的 app 端(測試與日後的橋接用)。drop 時等同斷線。
pub struct MemoryPeer {
    to_service: mpsc::Sender<InboundFrame>,
    from_service: mpsc::Receiver<OutboundFrame>,
}

impl MemoryPeer {
    /// 送一則文字 frame;服務端收滿時等待。
    pub async fn send_text(&self, text: String) -> Result<(), ChannelClosed> {
        self.send(InboundFrame::Text(text)).await
    }

    /// 送任意 frame;服務端收滿時等待。
    pub async fn send(&self, frame: InboundFrame) -> Result<(), ChannelClosed> {
        self.to_service.send(frame).await.map_err(|_| ChannelClosed)
    }

    /// 下一個服務端送出的 frame;服務端結束後回 None。
    pub async fn receive(&mut self) -> Option<OutboundFrame> {
        self.from_service.recv().await
    }
}

//! 協定的傳輸通道：連線處理只看收送的 frame,WebSocket 與記憶體各由一個 adapter 接上。

use std::pin::Pin;
use std::time::Duration;

use axum::body::Bytes;
use futures_util::{Sink, SinkExt, Stream, StreamExt, future, sink, stream};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use yawc::close::CloseCode;
use yawc::{Frame, OpCode};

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

/// 送出排好的 close frame 最多等多久(app 不讀時不卡住收尾)。
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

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

/// WebSocket adapter:讀到錯誤即視為斷線。ping 與 close 的回覆由 yawc 代送。
pub(crate) fn websocket<S>(socket: yawc::WebSocket<S>) -> Channel
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (socket_sink, socket_stream) = socket.split();
    let incoming = stream::unfold(Some(socket_stream), |socket_stream| async move {
        let mut socket_stream = socket_stream?;
        match socket_stream.next().await {
            Some(frame) if frame.opcode() == OpCode::Close => {
                flush_pending_close(&mut socket_stream).await;
                Some((InboundFrame::Close, None))
            }
            Some(frame) => inbound_from_frame(frame).map(|inbound| (inbound, Some(socket_stream))),
            None => {
                flush_pending_close(&mut socket_stream).await;
                None
            }
        }
    });
    let outgoing = socket_sink
        .with(|frame: OutboundFrame| future::ready(Ok::<_, yawc::WebSocketError>(frame_from_outbound(frame))))
        .sink_map_err(|_| ChannelClosed);
    Channel {
        incoming: Box::pin(incoming),
        outgoing: Box::pin(outgoing),
    }
}

/// yawc 收到 close 或協定錯誤時只把要回的 close frame 排進佇列，要再讀一次才會送出。
async fn flush_pending_close(socket_stream: &mut (impl Stream<Item = Frame> + Unpin)) {
    let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, socket_stream.next()).await;
}

/// 文字 frame 不是合法 UTF-8 時回 None(斷線)。
fn inbound_from_frame(frame: Frame) -> Option<InboundFrame> {
    match frame.opcode() {
        OpCode::Text => String::from_utf8(frame.payload().to_vec()).ok().map(InboundFrame::Text),
        OpCode::Binary | OpCode::Continuation => Some(InboundFrame::Binary),
        OpCode::Close => Some(InboundFrame::Close),
        OpCode::Ping | OpCode::Pong => Some(InboundFrame::Control),
    }
}

fn frame_from_outbound(frame: OutboundFrame) -> Frame {
    match frame {
        OutboundFrame::Text(text) => Frame::text(text),
        OutboundFrame::Ping => Frame::ping(Bytes::new()),
        OutboundFrame::Close { code, reason } => Frame::close(CloseCode::from(code), reason),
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

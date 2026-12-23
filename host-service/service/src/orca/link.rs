use std::time::Duration;

use axum::body::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::time::Instant;
use yawc::{Frame, OpCode, Options, WebSocket};

use super::pairing::Pairing;
use super::secure_channel::{ClientHandshake, ReadyRejection, SecureChannel};

pub const PROTOCOL_VERSION: u64 = 3;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024 + 64;
const CLOSE_REFUSED: u16 = 4001;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectFailure {
    NotRunning,
    PairingRejected,
    NotMobile,
    Incompatible,
}

impl ConnectFailure {
    pub fn code(self) -> &'static str {
        match self {
            ConnectFailure::NotRunning => "orca_not_running",
            ConnectFailure::PairingRejected => "orca_pairing_rejected",
            ConnectFailure::NotMobile => "orca_pairing_not_mobile",
            ConnectFailure::Incompatible => "orca_incompatible",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrcaFeatures {
    pub chats: bool,
    pub answers: bool,
    pub terminal_screen: bool,
}

impl OrcaFeatures {
    fn from_capabilities(capabilities: &[Value]) -> Self {
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        OrcaFeatures {
            chats: has("agent-session.structured.v1"),
            answers: has("agent-session.current-requests.v1"),
            terminal_screen: has("terminal.binary-stream.v1"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkTiming {
    pub connect_timeout: Duration,
    pub ping_interval: Duration,
    pub silence_timeout: Duration,
}

pub(crate) struct OrcaLink {
    wire: Wire,
    pub features: OrcaFeatures,
}

pub(crate) async fn connect(pairing: &Pairing, timing: LinkTiming) -> Result<OrcaLink, ConnectFailure> {
    tokio::time::timeout(timing.connect_timeout, establish(pairing))
        .await
        .unwrap_or(Err(ConnectFailure::NotRunning))
}

async fn establish(pairing: &Pairing) -> Result<OrcaLink, ConnectFailure> {
    let public_key = pairing.public_key().ok_or(ConnectFailure::PairingRejected)?;
    let url = format!("ws://{}/", pairing.address).parse().map_err(|_| ConnectFailure::NotRunning)?;
    let options = Options::default()
        .with_max_payload_read(MAX_FRAME_BYTES)
        .with_max_read_buffer(2 * MAX_FRAME_BYTES);
    let mut socket = WebSocket::connect(url).with_options(options).await.map_err(|_| ConnectFailure::NotRunning)?;

    let handshake = ClientHandshake::new(public_key).map_err(|_| ConnectFailure::NotRunning)?;
    send(&mut socket, handshake.hello()).await?;
    let ready = match next_text(&mut socket).await {
        Received::Text(text) => text,
        Received::Closed(Some(CLOSE_REFUSED)) => return Err(ConnectFailure::Incompatible),
        Received::Closed(_) => return Err(ConnectFailure::NotRunning),
    };
    let channel = handshake.accept(&ready).map_err(|rejection| match rejection {
        ReadyRejection::DifferentOrca => ConnectFailure::PairingRejected,
        ReadyRejection::Unsupported => ConnectFailure::Incompatible,
    })?;
    let mut wire = Wire { socket, channel };

    let transcript_hash = wire.channel.transcript_hash().to_owned();
    let token = pairing.device_token.as_str();
    wire.send(&json!({ "type": "e2ee_auth", "v": 2, "transcriptHashB64": transcript_hash, "deviceToken": token }))
        .await?;
    let reply = wire.receive().await?;
    if reply != json!({ "type": "e2ee_authenticated", "v": 2, "transcriptHashB64": transcript_hash }) {
        return Err(match reply["error"]["code"].as_str() {
            Some("unauthorized" | "device_revoked") => ConnectFailure::PairingRejected,
            Some("registry_unavailable") => ConnectFailure::NotRunning,
            _ => ConnectFailure::Incompatible,
        });
    }

    let status = wire.call(token, "status.get").await?;
    if status["deviceScope"].as_str().is_some_and(|scope| scope != "mobile") {
        return Err(ConnectFailure::NotMobile);
    }
    let version = |field: &str| status[field].as_u64().ok_or(ConnectFailure::Incompatible);
    if !(version("minCompatibleRuntimeClientVersion")?..=version("runtimeProtocolVersion")?).contains(&PROTOCOL_VERSION) {
        return Err(ConnectFailure::Incompatible);
    }
    let features = OrcaFeatures::from_capabilities(status["capabilities"].as_array().map_or(&[], Vec::as_slice));
    Ok(OrcaLink { wire, features })
}

impl OrcaLink {
    pub async fn wait_until_closed(mut self, timing: LinkTiming) {
        let mut pings = tokio::time::interval_at(Instant::now() + timing.ping_interval, timing.ping_interval);
        let mut heard_at = Instant::now();
        loop {
            tokio::select! {
                frame = self.wire.socket.next() => match frame {
                    None => return,
                    Some(frame) if frame.opcode() == OpCode::Close => return,
                    Some(_) => heard_at = Instant::now(),
                },
                _ = pings.tick() => {
                    if heard_at.elapsed() >= timing.silence_timeout || self.wire.socket.send(Frame::ping(Bytes::new())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

type Socket = WebSocket<yawc::MaybeTlsStream<tokio::net::TcpStream>>;

struct Wire {
    socket: Socket,
    channel: SecureChannel,
}

impl Wire {
    async fn send(&mut self, message: &Value) -> Result<(), ConnectFailure> {
        let frame = self.channel.seal(&message.to_string());
        send(&mut self.socket, frame).await
    }

    async fn receive(&mut self) -> Result<Value, ConnectFailure> {
        match next_text(&mut self.socket).await {
            Received::Text(frame) => {
                let text = self.channel.open(&frame).ok_or(ConnectFailure::Incompatible)?;
                serde_json::from_str(&text).map_err(|_| ConnectFailure::Incompatible)
            }
            Received::Closed(Some(CLOSE_REFUSED)) => Err(ConnectFailure::PairingRejected),
            Received::Closed(_) => Err(ConnectFailure::NotRunning),
        }
    }

    async fn call(&mut self, token: &str, method: &str) -> Result<Value, ConnectFailure> {
        const REQUEST_ID: &str = "purrdr-status";
        self.send(&json!({ "id": REQUEST_ID, "deviceToken": token, "method": method })).await?;
        loop {
            let mut reply = self.receive().await?;
            if reply["id"] != REQUEST_ID {
                continue;
            }
            return match (reply["ok"].as_bool(), reply["error"]["code"].as_str()) {
                (Some(true), _) => Ok(reply["result"].take()),
                (_, Some("unauthorized")) => Err(ConnectFailure::PairingRejected),
                _ => Err(ConnectFailure::Incompatible),
            };
        }
    }
}

enum Received {
    Text(String),
    Closed(Option<u16>),
}

async fn send(socket: &mut Socket, text: String) -> Result<(), ConnectFailure> {
    socket.send(Frame::text(Bytes::from(text))).await.map_err(|_| ConnectFailure::NotRunning)
}

async fn next_text(socket: &mut Socket) -> Received {
    while let Some(frame) = socket.next().await {
        match frame.opcode() {
            OpCode::Text => {
                if let Ok(text) = String::from_utf8(frame.payload().to_vec()) {
                    return Received::Text(text);
                }
            }
            OpCode::Close => {
                return Received::Closed(frame.payload().get(..2).map(|code| u16::from_be_bytes([code[0], code[1]])));
            }
            _ => {}
        }
    }
    Received::Closed(None)
}

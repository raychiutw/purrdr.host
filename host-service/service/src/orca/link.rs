use std::collections::HashMap;
use std::time::Duration;

use axum::body::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use yawc::{Frame, OpCode, Options, WebSocket};

use super::calls::{CallFailure, Event, OrcaCalls, Outgoing};
use super::pairing::Pairing;
use super::secure_channel::{ClientHandshake, ReadyRejection, SecureChannel};
use super::terminal_frame;

pub const PROTOCOL_VERSION: u64 = 3;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024 + 64;
const CLOSE_REFUSED: u16 = 4001;
const CHATS: &str = "agent-session.structured.v1";
const QUEUED_MESSAGES: &str = "agent-session.queued-messages.v2";
const CONVERSATION_STOP: &str = "agent-session.conversation-stop.v1";
const CURRENT_REQUESTS: &str = "agent-session.current-requests.v1";
const QUESTION_ANSWERS: &str = "agent-session.question-answers.v1";
/// 從別的裝置開新對話要用到的:重送不會開兩次、選聊天畫面或命令列、選模型與推理強度。
const LAUNCH: [&str; 4] = [
    "agent.launch.v2",
    "agent.launch.replay-required.v1",
    "agent.launch.surface.v1",
    "agent.launch.chat-options.v1",
];
const CLIENT_CAPABILITIES: [&str; 10] = [
    CHATS,
    LAUNCH[0],
    CURRENT_REQUESTS,
    "agent-session.structured.claude.v1",
    "agent-session.structured.registered-agents.v1",
    "agent-session.structured.pi-dialogs.v1",
    "agent-session.turn-item.v1",
    "agent-session.background-task-stop.v1",
    "agent-session.background-task-row-stop.v1",
    "agent-session.background-task-child-views.v1",
];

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
    pub sends: bool,
    pub stops: bool,
    pub answers: bool,
    pub terminal_screen: bool,
    pub groups: bool,
    pub launches: bool,
    pub creates_bots: bool,
    pub suggests: bool,
    /// 手機配對的連線能把附件傳進 Orca。
    pub attaches: bool,
    pub group_attaches: bool,
    /// 手機配對的連線能讀 Bot 的「需要你」項目並回答上面的問題。
    pub items: bool,
    /// 項目回覆認得 `requestId`,同一個動作不會留下兩則。
    pub dedupes_item_replies: bool,
}

impl OrcaFeatures {
    fn from_capabilities(capabilities: &[Value]) -> Self {
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        OrcaFeatures {
            chats: has(CHATS),
            sends: has(QUEUED_MESSAGES),
            stops: has(CONVERSATION_STOP),
            answers: has(CURRENT_REQUESTS) && has(QUESTION_ANSWERS),
            terminal_screen: has("terminal.binary-stream.v1"),
            groups: has("bots.groups.v1"),
            launches: LAUNCH.into_iter().all(has),
            creates_bots: has("bots.create.v1"),
            suggests: has("agent-session.prompt-suggestions.v1"),
            attaches: has("agent-session.attachments.phone.v1"),
            group_attaches: has("agent-session.attachments.phone.v1") && has("bots.group-attachments.v1"),
            // 沒有 `questionId` 就擋不住答到被換掉的問題,整個不做。
            items: has("bots.items.v1") && has("bots.item-comment-question-id.v1"),
            dedupes_item_replies: has("bots.item-comment-request-id.v1"),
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
    token: String,
    pub features: OrcaFeatures,
    /// 只拿來顯示,不用來判斷功能。
    pub version: Option<String>,
    pub calls: OrcaCalls,
    outgoing: mpsc::UnboundedReceiver<Outgoing>,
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
    let auth = json!({
        "type": "e2ee_auth",
        "v": 2,
        "transcriptHashB64": transcript_hash,
        "deviceToken": token,
        "clientCapabilities": CLIENT_CAPABILITIES,
    });
    wire.send(&auth).await?;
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
    let (calls, outgoing) = OrcaCalls::channel();
    Ok(OrcaLink {
        wire,
        token: token.to_owned(),
        features,
        version: status["appVersion"].as_str().map(str::to_owned),
        calls,
        outgoing,
    })
}

struct Waiting {
    replies: mpsc::Sender<Event>,
    is_subscription: bool,
}

#[derive(Default)]
struct Waitings {
    askers: HashMap<String, Waiting>,
    streams: HashMap<u32, String>,
}

impl OrcaLink {
    pub async fn serve_until_closed(mut self, timing: LinkTiming) {
        self.serve(timing).await;
        self.outgoing.close();
        while let Ok(unsent) = self.outgoing.try_recv() {
            unsent.not_sent();
        }
    }

    async fn serve(&mut self, timing: LinkTiming) {
        let mut pings = tokio::time::interval_at(Instant::now() + timing.ping_interval, timing.ping_interval);
        let mut heard_at = Instant::now();
        let mut waiting = Waitings::default();
        loop {
            tokio::select! {
                frame = self.wire.socket.next() => match frame {
                    None => return,
                    Some(frame) if frame.opcode() == OpCode::Close => return,
                    Some(frame) => {
                        heard_at = Instant::now();
                        if frame.opcode() == OpCode::Text {
                            let Some(message) = self.wire.open(frame.payload()) else { return };
                            waiting.deliver(message);
                        } else if frame.opcode() == OpCode::Binary {
                            let Some(bytes) = self.wire.channel.open_binary(frame.payload()) else { return };
                            waiting.deliver_binary(bytes.into());
                        }
                    }
                },
                Some(outgoing) = self.outgoing.recv() => {
                    let message = match outgoing {
                        Outgoing::Request { id, method, params, replies, is_subscription } => {
                            let message = request(&id, &self.token, method, params);
                            waiting.askers.insert(id, Waiting { replies, is_subscription });
                            message
                        }
                        Outgoing::Forget { id, unsubscribe } => {
                            waiting.forget(&id);
                            let Some((method, params)) = unsubscribe else { continue };
                            request(&self.calls.next_id(), &self.token, method, params)
                        }
                    };
                    if self.wire.send(&message).await.is_err() {
                        return;
                    }
                }
                _ = pings.tick() => {
                    if heard_at.elapsed() >= timing.silence_timeout || self.wire.socket.send(Frame::ping(Bytes::new())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

fn request(id: &str, token: &str, method: &str, params: Value) -> Value {
    let mut message = json!({ "id": id, "deviceToken": token, "method": method });
    if !params.is_null() {
        message["params"] = params;
    }
    message
}

impl Waitings {
    fn deliver(&mut self, mut message: Value) {
        let Some(id) = message["id"].as_str().map(str::to_owned) else { return };
        let Some(asker) = self.askers.get(&id) else { return };
        let is_accepted = message["ok"] == true;
        let reply = if is_accepted {
            Ok(message["result"].take())
        } else {
            let error = &message["error"];
            let code = ["refusal", "botFailure"].iter().find_map(|kind| error["data"][kind]["code"].as_str());
            let code = code.or(error["code"].as_str());
            Err(CallFailure::Refused(code.unwrap_or_default().to_owned()))
        };
        if let Ok(reply) = &reply
            && asker.is_subscription
            && reply["type"] == "subscribed"
            && let Some(stream) = reply["streamId"].as_u64().and_then(|stream| u32::try_from(stream).ok())
        {
            self.streams.insert(stream, id.clone());
        }
        if asker.replies.try_send(Event::Reply(reply)).is_err() || !asker.is_subscription || !is_accepted {
            self.forget(&id);
        }
    }

    fn deliver_binary(&mut self, bytes: Bytes) {
        let Some(id) = terminal_frame::stream_id(&bytes).and_then(|stream| self.streams.get(&stream)) else {
            return;
        };
        let is_taken = self.askers.get(id).is_some_and(|asker| asker.replies.try_send(Event::Binary(bytes)).is_ok());
        if !is_taken {
            let id = id.clone();
            self.forget(&id);
        }
    }

    fn forget(&mut self, id: &str) {
        self.askers.remove(id);
        self.streams.retain(|_, asker| asker != id);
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

    fn open(&mut self, payload: &[u8]) -> Option<Value> {
        let text = self.channel.open(std::str::from_utf8(payload).ok()?)?;
        serde_json::from_str(&text).ok()
    }

    async fn receive(&mut self) -> Result<Value, ConnectFailure> {
        match next_text(&mut self.socket).await {
            Received::Text(frame) => self.open(frame.as_bytes()).ok_or(ConnectFailure::Incompatible),
            Received::Closed(Some(CLOSE_REFUSED)) => Err(ConnectFailure::PairingRejected),
            Received::Closed(_) => Err(ConnectFailure::NotRunning),
        }
    }

    async fn call(&mut self, token: &str, method: &str) -> Result<Value, ConnectFailure> {
        const REQUEST_ID: &str = "purrdr-status";
        self.send(&request(REQUEST_ID, token, method, Value::Null)).await?;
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

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::orca::secure_channel::answer_hello;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
const SECRET: [u8; 32] = [0x22; 32];
pub const PUBLIC_KEY: &str = "D6poTtKIZ7l/Smot7l34zpdOdrcBjj8iocTPJnhXDyA=";

pub fn pairing_link(overrides: &Value) -> String {
    let mut offer = json!({
        "v": 2,
        "endpoint": "ws://127.0.0.1:6768",
        "deviceToken": TOKEN,
        "publicKeyB64": PUBLIC_KEY,
        "pairedDeviceId": "device-1",
        "scope": "mobile",
    });
    for (field, value) in overrides.as_object().unwrap() {
        if value.is_null() {
            offer.as_object_mut().unwrap().remove(field);
        } else {
            offer[field] = value.clone();
        }
    }
    format!("orca://pair?code={}", URL_SAFE_NO_PAD.encode(offer.to_string()))
}

pub fn recorded_status() -> Value {
    let path = super::package_directory().join("../../fixtures/orca-1.4.319/status.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    Normal,
    RefusesHandshake,
    HangsUp,
    GoesSilent,
}

struct Shared {
    behavior: Mutex<Behavior>,
    status: Mutex<Value>,
    paired: Mutex<bool>,
    dials: Mutex<Vec<Instant>>,
    received: Mutex<Vec<Value>>,
    revoked: tokio::sync::Notify,
}

pub struct FakeOrca {
    shared: Arc<Shared>,
    address: SocketAddr,
    server: Option<JoinHandle<()>>,
}

impl FakeOrca {
    pub async fn start() -> Self {
        let mut orca = FakeOrca {
            shared: Arc::new(Shared {
                behavior: Mutex::new(Behavior::Normal),
                status: Mutex::new(recorded_status()),
                paired: Mutex::new(true),
                dials: Mutex::default(),
                received: Mutex::default(),
                revoked: tokio::sync::Notify::new(),
            }),
            address: "127.0.0.1:0".parse().unwrap(),
            server: None,
        };
        orca.listen().await;
        orca
    }

    pub async fn listen(&mut self) {
        let listener = TcpListener::bind(self.address).await.unwrap();
        self.address = listener.local_addr().unwrap();
        let shared = self.shared.clone();
        self.server = Some(tokio::spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                shared.dials.lock().unwrap().push(Instant::now());
                let shared = shared.clone();
                connections.spawn(async move {
                    let _ = serve(stream, &shared).await;
                });
            }
        }));
    }

    pub async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
    }

    pub fn link(&self) -> String {
        pairing_link(&json!({ "endpoint": format!("ws://{}", self.address) }))
    }

    pub fn behave(&self, behavior: Behavior) {
        *self.shared.behavior.lock().unwrap() = behavior;
    }

    pub fn set_status(&self, change: impl FnOnce(&mut Value)) {
        change(&mut self.shared.status.lock().unwrap());
    }

    pub fn revoke(&self) {
        *self.shared.paired.lock().unwrap() = false;
        self.shared.revoked.notify_waiters();
    }

    pub fn dials(&self) -> Vec<Instant> {
        self.shared.dials.lock().unwrap().clone()
    }

    pub fn received(&self) -> Vec<Value> {
        self.shared.received.lock().unwrap().clone()
    }
}

impl Drop for FakeOrca {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}

async fn serve(stream: TcpStream, shared: &Shared) -> Option<()> {
    let behavior = *shared.behavior.lock().unwrap();
    if behavior == Behavior::HangsUp {
        return None;
    }
    let mut socket = tokio_tungstenite::accept_async(stream).await.ok()?;
    let refuse = |reason: &'static str| CloseFrame {
        code: 4001.into(),
        reason: reason.into(),
    };
    let Message::Text(hello) = socket.next().await?.ok()? else { return None };
    let answer = answer_hello(&hello, SECRET, rand_bytes()).filter(|_| behavior != Behavior::RefusesHandshake);
    let Some((ready, mut channel)) = answer else {
        let _ = socket.close(Some(refuse("Invalid e2ee_hello v2"))).await;
        return None;
    };
    socket.send(Message::text(ready)).await.ok()?;

    let Message::Text(auth) = socket.next().await?.ok()? else { return None };
    let auth: Value = serde_json::from_str(&channel.open(&auth)?).unwrap();
    shared.received.lock().unwrap().push(auth.clone());
    let paired = *shared.paired.lock().unwrap();
    let hash = channel.transcript_hash().to_owned();
    if !paired || auth != json!({ "type": "e2ee_auth", "v": 2, "transcriptHashB64": hash, "deviceToken": TOKEN }) {
        let error = json!({ "type": "e2ee_error", "error": { "code": "unauthorized" } });
        socket.send(Message::text(channel.seal(&error.to_string()))).await.ok()?;
        let _ = socket.close(Some(refuse("Unauthorized"))).await;
        return None;
    }
    let authenticated = json!({ "type": "e2ee_authenticated", "v": 2, "transcriptHashB64": hash });
    socket.send(Message::text(channel.seal(&authenticated.to_string()))).await.ok()?;

    loop {
        let message = tokio::select! {
            message = socket.next() => message?.ok()?,
            () = shared.revoked.notified() => return None,
        };
        let Message::Text(request) = message else { continue };
        let request: Value = serde_json::from_str(&channel.open(&request)?).unwrap();
        shared.received.lock().unwrap().push(request.clone());
        let keepalive = channel.seal(&json!({ "_keepalive": true }).to_string());
        socket.send(Message::text(keepalive)).await.ok()?;
        let status = shared.status.lock().unwrap().clone();
        let reply = if request["method"] == "status.get" {
            json!({ "id": request["id"], "ok": true, "result": status, "_meta": { "runtimeId": status["runtimeId"] } })
        } else {
            json!({ "id": request["id"], "ok": false, "error": { "code": "method_not_found", "message": "" } })
        };
        socket.send(Message::text(channel.seal(&reply.to_string()))).await.ok()?;
        if behavior == Behavior::GoesSilent {
            std::future::pending::<()>().await;
        }
    }
}

fn rand_bytes() -> [u8; 32] {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).unwrap();
    bytes
}

pub fn another_public_key() -> String {
    STANDARD.encode([9u8; 32])
}

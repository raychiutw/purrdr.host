//! 中繼 client 的配對(ADR-0030、ADR-0032):只用 client 的公開介面,
//! 對面是行程內真的主機服務(真的 `purrdr pair` 連結、握手層、裝置檔、核准機制)加假中繼。
//! 核准後的憑證以獨立的參考 app(`support::relay_app`)驗證真的能連。

use crate::support;

use std::sync::Arc;
use std::time::SystemTime;

use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::handshake;
use purrdr_host_service::relay::session::{ByteChannel, Established};
use purrdr_host_service::relay::{Pairing, PairingStore, RelayKey, RelayRuntime};
use purrdr_relay_cli::{Controls, Outcome};
use purrdr_relay_client::test_support::{BoxFuture, Connector, Dial, DialError, Incoming, Wire};
use purrdr_relay_client::{Cancelled, Chat, ChatStatus, Client, Credentials, Error, Stage};
use purrdr_relay_wire::frame::Frame;
use purrdr_relay_wire::pairing_wire::{PairingStatus, host_fingerprint, pair_link};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::fake_relay::{FakeConnection, FakeRelay};
use support::relay_app::{App, SUITE, pairing_app_key_of_link};
use support::{FakeHerdr, HANG_LIMIT, TestHostService, recorded, start_service_with_relay};
use tempfile::TempDir;

use crate::relay_pairing_flow::Approver;

const HOST_SECRET: [u8; 32] = [0x42; 32];
const KEY: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";
const DEVICE_TOKEN_LENGTH: usize = "purrdr_dt_".len() + 64;

pub struct Env {
    pub service: TestHostService,
    pub relay: FakeRelay,
    pub connection: FakeConnection,
    client: Client,
    herdr: FakeHerdr,
    directory: TempDir,
}

impl Env {
    pub async fn start() -> Env {
        Env::with_chats(recorded("session.snapshot.ndjson")).await
    }

    async fn with_chats(snapshot: Value) -> Env {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("host-identity.json"),
            json!({"noise_secret": "42".repeat(32), "signing_seed": "17".repeat(32)}).to_string(),
        )
        .unwrap();
        PairingStore::new(directory.path())
            .save(&Pairing {
                key: RelayKey::parse(KEY).unwrap(),
                relay_url: "https://relay.example".to_owned(),
            })
            .unwrap();
        let relay = FakeRelay::new();
        let service = start_host(&herdr, &directory, &relay).await;
        let connection = within(relay.wait_for_connection(1)).await;
        Env {
            service,
            client: Client::with_connector(Arc::new(relay.clone())),
            relay,
            connection,
            herdr,
            directory,
        }
    }

    /// 主機服務重新啟動:配對過的裝置還在,等待接回的 session 不在了。
    pub async fn restart_host(self) -> Env {
        drop(self.service);
        let service = start_host(&self.herdr, &self.directory, &self.relay).await;
        let connection = within(self.relay.wait_for_connection(2)).await;
        Env { service, connection, ..self }
    }

    fn host_log(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("logs/host-service.log")).unwrap_or_default()
    }

    /// 主機上 `purrdr pair` 印出的連結,而且中繼已經認得它的配對用金鑰。
    pub async fn link(&self) -> String {
        let state = self.directory.path().to_string_lossy().into_owned();
        let arguments = ["pair", "--address", "https://studio.example.ts.net", "--state-dir", &state].map(str::to_owned);
        let run = move || management::run(&arguments, Platform::current(), &SocketEnvironment::default(), SystemTime::now());
        let output = within(tokio::task::spawn_blocking(run)).await.unwrap().unwrap();
        let link = output.lines().find_map(|line| line.strip_prefix("  Link:         ")).unwrap().to_owned();
        within(self.connection.wait_until_app_key_is_listed(&pairing_app_key_of_link(&link), true)).await;
        link
    }

    pub fn pair(&self, link: &str) -> purrdr_relay_client::Pairing {
        self.client.pair_over_relay(link, "Laptop").unwrap()
    }

    fn edit_devices(&self, edit: impl FnOnce(&mut Value)) {
        let path = self.service.state_path.join("devices.json");
        let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut state);
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    }
}

async fn start_host(herdr: &FakeHerdr, directory: &TempDir, relay: &FakeRelay) -> TestHostService {
    let runtime = RelayRuntime {
        backend: relay.backend(),
        handshake: Some(handshake::handshake(HOST_SECRET)),
        device_poll: Some(crate::support::APPROVAL_POLL),
        ..RelayRuntime::default()
    };
    start_service_with_relay(herdr.socket.clone(), directory.path().to_owned(), runtime).await
}

pub async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_LIMIT, future).await.expect("等太久")
}

pub async fn next(pairing: &mut purrdr_relay_client::Pairing) -> Result<Stage, Error> {
    within(pairing.next()).await.expect("還有下一個階段")
}

/// 走到等核准,回驗證碼。
pub async fn waiting(pairing: &mut purrdr_relay_client::Pairing) -> String {
    assert!(matches!(next(pairing).await, Ok(Stage::Connecting)));
    match next(pairing).await {
        Ok(Stage::WaitingForApproval { verification_code }) => verification_code,
        other => panic!("應該等核准:{other:?}"),
    }
}

/// 配對並核准,回憑證。
async fn approved(env: &Env) -> Credentials {
    let mut approver = Approver::connect(&env.service).await;
    let mut pairing = env.client.pair_over_relay(&env.link().await, "Laptop").unwrap();
    let verification_code = waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    approver.answer(&approval_id, true, Some(&verification_code)).await;
    match next(&mut pairing).await {
        Ok(Stage::Approved(credentials)) => credentials,
        other => panic!("應該核准:{other:?}"),
    }
}

fn snapshot(workspaces: Value, tabs: Value, agents: Value) -> Value {
    json!({"id": "purrdr:1", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": workspaces, "tabs": tabs, "agents": agents
    }}})
}

fn agent(tab: &str, pane: &str, status: &str) -> Value {
    json!({"pane_id": pane, "workspace_id": "w1", "tab_id": tab, "agent": "claude", "agent_status": status})
}

fn chat(name: &str, workspace: &str, status: ChatStatus) -> (String, String, ChatStatus) {
    (name.to_owned(), workspace.to_owned(), status)
}

fn shown(chats: Vec<Chat>) -> Vec<(String, String, ChatStatus)> {
    chats.into_iter().map(|chat| (chat.name, chat.workspace, chat.status)).collect()
}

pub async fn from_host(wire: &mut Wire) -> Vec<u8> {
    loop {
        match within(wire.incoming.recv()).await.expect("連線結束") {
            Incoming::Binary(bytes) => return bytes,
            Incoming::Text(_) => {}
            Incoming::Ping => {}
            Incoming::Closed(code) => panic!("連線結束:{code:?}"),
        }
    }
}

/// 用核准後的憑證重新連線,回主機對 `hello` 的回應。
async fn hello_with(relay: &FakeRelay, credentials: &Credentials) -> Value {
    let mut wire = Connector::connect(relay, credentials.dial()).await.expect("中繼認得長期金鑰");
    let app = App::from_seed([3; 64]);
    wire.outgoing.send(app.hello(1, &[SUITE]).into_bytes()).await.unwrap();
    let reply = String::from_utf8(from_host(&mut wire).await).unwrap();
    let handshake = app.answer(&[SUITE], &reply, credentials.host_fingerprint(), None).unwrap();
    wire.outgoing.send(handshake.noise_message_1.clone()).await.unwrap();
    let (mut channel, _) = handshake.finish(&from_host(&mut wire).await).unwrap();
    wire.outgoing.send(channel.auth(credentials.device_token())).await.unwrap();
    let hello = json!({"type": "hello", "request_id": "h", "protocol_version": 1}).to_string();
    wire.outgoing.send(channel.text(&hello)).await.unwrap();
    let (_, content) = channel.open(&from_host(&mut wire).await).unwrap();
    serde_json::from_slice(&content).unwrap()
}

#[tokio::test]
async fn a_link_from_the_host_pairs_after_approval_and_the_credentials_work() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let link = env.link().await;

    let mut pairing = env.client.pair_over_relay(&link, "Laptop").unwrap();
    let verification_code = waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["outcome"], "approved", "{answered}");

    let Ok(Stage::Approved(credentials)) = next(&mut pairing).await else {
        panic!("應該核准");
    };
    assert!(within(pairing.next()).await.is_none());
    assert_ne!(credentials.dial().app_key, pairing_app_key_of_link(&link), "換成長期金鑰");
    assert_eq!(hello_with(&env.relay, &credentials).await["type"], "welcome");
}

#[tokio::test]
async fn a_pasted_link_leads_to_the_chats_of_the_host_over_the_long_term_key() {
    let env = Env::start().await;
    let credentials = approved(&env).await;
    let credentials = Credentials::from_secret_string(&credentials.to_secret_string()).unwrap();
    let connection = within(env.client.connect(&credentials)).await.unwrap();

    let expected = [
        chat("1", "garden-journal", ChatStatus::Idle),
        chat("2", "garden-journal", ChatStatus::Working),
        chat("3", "garden-journal", ChatStatus::Working),
    ];
    assert_eq!(shown(within(connection.chats()).await.unwrap()), expected);
    assert_eq!(shown(within(connection.chats()).await.unwrap()), expected, "同一條連線可以再讀");

    let presented = env.relay.app_keys_presented();
    assert_eq!(presented.len(), 2, "配對一次、連線一次");
    assert_eq!(presented[1], credentials.dial().app_key);
    assert_ne!(presented[1], presented[0], "不再用配對用金鑰");
}

#[tokio::test]
async fn a_chat_is_a_tab_with_an_agent_named_without_control_characters() {
    let workspaces = json!([{"workspace_id": "w1", "label": "gar\u{1b}[31mden\n"}]);
    let tabs = json!([
        {"tab_id": "w1:t1", "workspace_id": "w1", "label": "\u{1b}]0;x\u{7}csv\r\n\u{202e}export\u{9b}2J"},
        {"tab_id": "w1:t2", "workspace_id": "w1", "label": "\u{7}"},
        {"tab_id": "w1:t3", "workspace_id": "w1", "label": "terminal only"},
        {"tab_id": "w1:t4", "workspace_id": "w1", "label": "later"}
    ]);
    let agents = json!([
        agent("w1:t1", "w1:p1", "blocked"),
        agent("w1:t1", "w1:p2", "idle"),
        agent("w1:t2", "w1:p3", "done"),
        agent("w1:t4", "w1:p4", "unknown"),
    ]);
    let env = Env::with_chats(snapshot(workspaces, tabs, agents)).await;
    let connection = within(env.client.connect(&approved(&env).await)).await.unwrap();
    assert_eq!(
        shown(within(connection.chats()).await.unwrap()),
        [
            chat("]0;xcsvexport2J", "gar[31mden", ChatStatus::NeedsYou),
            chat("gar[31mden", "gar[31mden", ChatStatus::Done),
            chat("later", "gar[31mden", ChatStatus::Unknown),
        ]
    );
}

#[tokio::test]
async fn a_host_without_chats_gives_an_empty_list() {
    let env = Env::with_chats(snapshot(json!([]), json!([]), json!([]))).await;
    let connection = within(env.client.connect(&approved(&env).await)).await.unwrap();
    assert_eq!(within(connection.chats()).await, Ok(vec![]));
}

#[tokio::test]
async fn a_dropped_connection_resumes_and_the_requests_around_it_are_answered() {
    let env = Env::start().await;
    let credentials = approved(&env).await;
    let connection = within(env.client.connect(&credentials)).await.unwrap();
    let before = within(connection.chats()).await.unwrap();

    let (during, ()) = within(async { tokio::join!(connection.chats(), env.connection.drop_apps(None)) }).await;
    assert_eq!(during, Ok(before.clone()));
    assert_eq!(within(connection.chats()).await, Ok(before));

    let log = env.host_log();
    assert!(log.contains("relay app resumed"), "{log}");
    assert!(!log.contains("resync required"), "{log}");
    assert_eq!(env.relay.app_keys_presented().len(), 3, "配對、連線、接回各一次,沒有重新配對");
}

#[tokio::test]
async fn a_host_that_forgot_the_session_is_connected_to_afresh_without_pairing_again() {
    let env = Env::start().await;
    let credentials = approved(&env).await;
    let connection = within(env.client.connect(&credentials)).await.unwrap();
    let before = within(connection.chats()).await.unwrap();

    let env = env.restart_host().await;
    assert_eq!(within(connection.chats()).await, Ok(before));
    let log = env.host_log();
    assert!(log.contains("resync required: reason=unknown_session"), "{log}");
    assert!(!log.contains("relay app resumed"), "{log}");
}

#[tokio::test]
async fn a_revoked_device_cannot_connect() {
    let env = Env::start().await;
    let credentials = approved(&env).await;
    let devices = env.service.store();
    for device in devices.devices().unwrap() {
        devices.revoke(&device.device_id, SystemTime::now()).unwrap();
    }
    let refused = within(env.client.connect(&credentials)).await.unwrap_err();
    assert!(matches!(refused, Error::DeviceRevoked | Error::AccessRefused), "{refused:?}");
}

#[tokio::test]
async fn a_denied_device_is_told_so() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut pairing = env.client.pair_over_relay(&env.link().await, "Laptop").unwrap();
    waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    approver.answer(&approval_id, false, None).await;
    assert_eq!(next(&mut pairing).await.err(), Some(Error::Denied));
}

/// 第一條連線(配對)在測試說了之後,app 送的到不了主機,主機送的先留著等測試放行;其他連線照常。
struct FailingLine {
    relay: FakeRelay,
    pairing: std::sync::Mutex<Option<Held>>,
}

struct Held {
    failing: tokio::sync::oneshot::Receiver<()>,
    /// 主機送來的每一筆。
    arrived: tokio::sync::mpsc::UnboundedSender<()>,
    released: tokio::sync::oneshot::Receiver<()>,
}

impl Connector for FailingLine {
    fn connect(&self, dial: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
        let held = self.pairing.lock().unwrap().take();
        Box::pin(async move {
            let mut line = self.relay.connect(dial).await?;
            let Some(mut held) = held else { return Ok(line) };
            let (to_client, incoming) = tokio::sync::mpsc::channel(64);
            let (outgoing, mut from_client) = tokio::sync::mpsc::channel(64);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = &mut held.failing => break,
                        Some(message) = from_client.recv() => line.outgoing.send(message).await.unwrap(),
                        Some(message) = line.incoming.recv() => to_client.send(message).await.unwrap(),
                    }
                }
                drop(from_client);
                let mut waiting = Vec::new();
                loop {
                    tokio::select! {
                        _ = &mut held.released => break,
                        Some(message) = line.incoming.recv() => {
                            waiting.push(message);
                            let _ = held.arrived.send(());
                        }
                    }
                }
                for message in waiting {
                    let _ = to_client.send(message).await;
                }
            });
            Ok(Wire { incoming, outgoing })
        })
    }
}

/// 主機核准了、憑證也送出了,這時連線壞掉而使用者取消。
#[tokio::test]
async fn cancelling_as_the_approval_arrives_over_a_failing_line_leaves_no_device_on_the_host() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let (fail, failing) = tokio::sync::oneshot::channel();
    let (arrived, mut arrivals) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let client = Client::with_connector(Arc::new(FailingLine {
        relay: env.relay.clone(),
        pairing: std::sync::Mutex::new(Some(Held { failing, arrived, released })),
    }));
    let mut pairing = client.pair_over_relay(&env.link().await, "Laptop").unwrap();
    let verification_code = waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    fail.send(()).unwrap();
    approver.answer(&approval_id, true, Some(&verification_code)).await;
    for _ in ["核准", "關閉"] {
        within(arrivals.recv()).await.unwrap();
    }

    assert_eq!(devices_left(&env, "Laptop"), 1, "已經核准");
    let cancelling = tokio::spawn(pairing.cancel());
    release.send(()).unwrap();
    let Cancelled::Approved(credentials) = within(cancelling).await.unwrap() else {
        panic!("交回憑證");
    };
    within(client.revoke(&credentials)).await.unwrap();
    assert_eq!(devices_left(&env, "Laptop"), 0);
}

#[tokio::test]
async fn an_approval_that_expires_is_an_expired_link() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut pairing = env.client.pair_over_relay(&env.link().await, "Laptop").unwrap();
    let verification_code = waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    env.edit_devices(|state| {
        for device in state["devices"].as_array_mut().unwrap() {
            if device["device_id"] == approval_id {
                device["approval_expires_at"] = json!(1);
            }
        }
    });
    approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(next(&mut pairing).await.err(), Some(Error::LinkExpired));
}

#[tokio::test]
async fn a_link_that_was_already_used_or_has_expired_is_refused() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let used = env.link().await;
    let mut first = env.client.pair_over_relay(&used, "Laptop").unwrap();
    waiting(&mut first).await;
    let approval_id = approver.opened().await;
    approver.answer(&approval_id, false, None).await;
    assert_eq!(next(&mut first).await.err(), Some(Error::Denied));
    within(env.connection.wait_until_app_key_is_listed(&pairing_app_key_of_link(&used), false)).await;

    let expired = env.link().await;
    env.edit_devices(|state| {
        for code in state["pairing_codes"].as_array_mut().unwrap() {
            code["expires_at"] = json!(1);
        }
    });

    let mut refusals = Vec::new();
    for link in [used, expired] {
        let mut pairing = env.client.pair_over_relay(&link, "Laptop").unwrap();
        assert!(matches!(next(&mut pairing).await, Ok(Stage::Connecting)));
        refusals.push(next(&mut pairing).await.unwrap_err());
    }
    assert_eq!(refusals, [Error::LinkRefused, Error::LinkExpired], "前者由中繼擋下,後者由主機回報");
}

#[tokio::test]
async fn another_host_in_the_room_gets_nothing_beyond_the_plaintext_hello() {
    let env = Env::start().await;
    let link = env.link().await;
    let start = link.find("&hf=").unwrap() + 4;
    let other = format!("{}{}{}", &link[..start], "A".repeat(43), &link[start + 43..]);

    let mut pairing = env.client.pair_over_relay(&other, "Laptop").unwrap();
    assert!(matches!(next(&mut pairing).await, Ok(Stage::Connecting)));
    assert_eq!(next(&mut pairing).await.err(), Some(Error::HostMismatch));

    let sent = env.connection.app_messages();
    assert_eq!(sent.len(), 1, "Noise 第一則沒有送出");
    assert!(serde_json::from_slice::<Value>(&sent[0]).unwrap()["kem_public_key"].is_string());
}

#[tokio::test]
async fn cancelling_while_waiting_withdraws_the_request() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut pairing = env.client.pair_over_relay(&env.link().await, "Laptop").unwrap();
    let verification_code = waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    drop(pairing);
    assert_eq!(approver.closed().await, approval_id);
    let answered = approver.answer(&approval_id, true, Some(&verification_code)).await;
    assert_eq!(answered["type"], "error", "沒有人拿著權杖的裝置不能核准:{answered}");
}

#[tokio::test]
async fn a_cancellation_the_host_heard_leaves_no_device_and_says_so() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut pairing = env.client.pair_over_relay(&env.link().await, "Laptop").unwrap();
    waiting(&mut pairing).await;
    let approval_id = approver.opened().await;
    let cancelled = within(pairing.cancel()).await;
    assert!(matches!(cancelled, Cancelled::Withdrawn), "{cancelled:?}");
    assert_eq!(approver.closed().await, approval_id);
    assert_eq!(devices_left(&env, "Laptop"), 0);
}

/// 工具寫出的內容;出現驗證碼時交給核准的一方。
struct Screen {
    text: String,
    lines: tokio::sync::mpsc::UnboundedSender<String>,
}

impl std::io::Write for Screen {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.text.push_str(std::str::from_utf8(bytes).unwrap());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.lines.send(self.text.clone());
        Ok(())
    }
}

/// 內容裡有沒有主機發過的裝置權杖;主機只存雜湊,所以比對每一段的雜湊。
fn shows_a_device_token(env: &Env, text: &str) -> bool {
    let state: Value = serde_json::from_slice(&std::fs::read(env.service.state_path.join("devices.json")).unwrap()).unwrap();
    let issued: Vec<&str> = state["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|device| device["token_sha256"].as_str())
        .collect();
    assert!(!issued.is_empty());
    let hash = |bytes: &[u8]| Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    text.as_bytes()
        .windows(DEVICE_TOKEN_LENGTH)
        .any(|window| issued.contains(&hash(window).as_str()))
}

#[tokio::test]
async fn a_device_token_would_be_noticed_in_the_output() {
    let env = Env::start().await;
    let credentials = approved(&env).await;
    assert_eq!(credentials.device_token().len(), DEVICE_TOKEN_LENGTH);
    assert!(shows_a_device_token(&env, &format!("token={}.", credentials.device_token())));
}

/// 一次小工具的執行;`stop`、`list_again` 是使用者的操作。
struct Tool {
    running: tokio::task::JoinHandle<(Outcome, String)>,
    shown: tokio::sync::mpsc::UnboundedReceiver<String>,
    stop: tokio::sync::mpsc::Sender<()>,
    list_again: Option<tokio::sync::mpsc::Sender<()>>,
    link: String,
}

impl Tool {
    async fn start(env: &Env, interactive: bool) -> Tool {
        let link = env.link().await;
        let (lines, shown) = tokio::sync::mpsc::unbounded_channel();
        let (stop, stops) = tokio::sync::mpsc::channel(2);
        let (again, agains) = tokio::sync::mpsc::channel(1);
        let controls = Controls {
            stop: stops,
            list_again: interactive.then_some(agains),
        };
        let client = Client::with_connector(Arc::new(env.relay.clone()));
        let pasted = link.clone();
        let running = tokio::spawn(async move {
            let mut screen = Screen { text: String::new(), lines };
            let outcome = purrdr_relay_cli::pair_and_list_chats(&client, &pasted, &mut screen, controls).await;
            (outcome, screen.text)
        });
        Tool {
            running,
            shown,
            stop,
            list_again: interactive.then_some(again),
            link,
        }
    }

    /// 等畫面出現 `text`,回當時的整個畫面。
    async fn shows(&mut self, text: &str) -> String {
        loop {
            let screen = within(self.shown.recv()).await.unwrap_or_else(|| panic!("結束了還沒出現 {text}"));
            if screen.contains(text) {
                return screen;
            }
        }
    }

    async fn approve(&mut self, approver: &mut Approver) {
        let approval_id = approver.opened().await;
        let screen = self.shows("Waiting for approval").await;
        let code = screen.trim_end().rsplit(' ').next().unwrap().to_owned();
        assert_eq!(approver.answer(&approval_id, true, Some(&code)).await["outcome"], "approved");
    }

    /// 等它結束;畫面不含連結與憑證。
    async fn finish(self, env: &Env) -> (Outcome, String) {
        let (outcome, text) = within(self.running).await.unwrap();
        let query = self.link.split_once('?').unwrap().1;
        for value in query.split('&').filter_map(|item| item.split_once('=')).map(|(_, value)| value) {
            assert!(!text.contains(value), "{value} 出現在:{text}");
        }
        for key in env.relay.app_keys_presented() {
            assert!(!text.contains(&key));
        }
        assert!(!shows_a_device_token(env, &text), "裝置權杖出現在:{text}");
        (outcome, text)
    }
}

/// 主機上還能用的小工具裝置有幾台(包括待核准的)。
fn devices_left(env: &Env, name: &str) -> usize {
    let devices = env.service.store().devices().unwrap();
    let left = devices.iter().filter(|device| device.name == name && device.revoked_at.is_none());
    left.count()
}

/// 核准後跑到結束。
async fn run_tool(env: &Env) -> (Outcome, String) {
    let mut approver = Approver::connect(&env.service).await;
    let mut tool = Tool::start(env, false).await;
    tool.approve(&mut approver).await;
    tool.finish(env).await
}

const REMOVED: &str = "This device was removed from the host.";

#[tokio::test]
async fn the_tool_pairs_lists_the_chats_and_removes_itself() {
    let env = Env::start().await;
    let (outcome, text) = run_tool(&env).await;
    assert_eq!(outcome, Outcome::Succeeded, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("Connecting") && lines[2].starts_with("Approved"), "{text}");
    assert_eq!(
        lines[3..],
        [
            "Chats on this host:",
            "  Idle       1 (garden-journal)",
            "  Working    2 (garden-journal)",
            "  Working    3 (garden-journal)",
            "Removing this device from the host... (Ctrl-C leaves at once)",
            REMOVED,
        ]
    );
    assert_eq!(devices_left(&env, purrdr_relay_cli::DEVICE_NAME), 0);
}

#[tokio::test]
async fn the_tool_explains_an_empty_list_without_failing() {
    let env = Env::with_chats(snapshot(json!([]), json!([]), json!([]))).await;
    let (outcome, text) = run_tool(&env).await;
    assert_eq!(outcome, Outcome::Succeeded, "{text}");
    assert!(text.contains("There are no chats on this host yet"), "{text}");
}

#[tokio::test]
async fn the_tool_removes_itself_after_a_failure_too() {
    let env = Env::with_chats(json!({"id": "purrdr:1", "error": {"code": "broken", "message": "x"}})).await;
    let (outcome, text) = run_tool(&env).await;
    assert_eq!(outcome, Outcome::Failed, "{text}");
    assert_eq!(text.lines().last(), Some(REMOVED), "{text}");
    assert_eq!(devices_left(&env, purrdr_relay_cli::DEVICE_NAME), 0);
}

#[tokio::test]
async fn a_host_whose_herdr_is_broken_is_explained_and_the_device_is_still_removed() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    for method in ["ping", "session.snapshot"] {
        env.herdr
            .set_reply(method, json!({"id": "purrdr:1", "error": {"code": "broken", "message": "x"}}));
    }
    let mut tool = Tool::start(&env, false).await;
    tool.approve(&mut approver).await;
    let (outcome, text) = tool.finish(&env).await;
    assert_eq!(outcome, Outcome::Failed, "{text}");
    assert!(text.lines().nth(3).unwrap().contains("herdr"), "{text}");
    assert_eq!(text.lines().last(), Some(REMOVED), "{text}");
    assert_eq!(devices_left(&env, purrdr_relay_cli::DEVICE_NAME), 0);
}

#[tokio::test]
async fn stopping_while_waiting_for_approval_leaves_nothing_to_approve() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut tool = Tool::start(&env, false).await;
    let approval_id = approver.opened().await;
    tool.shows("Waiting for approval").await;
    tool.stop.send(()).await.unwrap();
    assert_eq!(approver.closed().await, approval_id);
    let (outcome, text) = tool.finish(&env).await;
    assert_eq!(outcome, Outcome::Stopped, "{text}");
    assert_eq!(text.lines().last(), Some("The pairing request was withdrawn."), "{text}");
    assert_eq!(approver.answer(&approval_id, true, Some("000000")).await["type"], "error");
}

#[tokio::test]
async fn the_chats_can_be_listed_again_across_a_drop_and_stopping_then_removes_the_device() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut tool = Tool::start(&env, true).await;
    tool.approve(&mut approver).await;
    tool.shows("Press Enter to list the chats again").await;
    assert_eq!(devices_left(&env, purrdr_relay_cli::DEVICE_NAME), 1);
    env.connection.drop_apps(None).await;
    tool.list_again.as_ref().unwrap().send(()).await.unwrap();
    while tool.shows("Chats on this host:").await.matches("Chats on this host:").count() < 2 {}
    tool.stop.send(()).await.unwrap();
    let (outcome, text) = tool.finish(&env).await;
    assert_eq!(outcome, Outcome::Stopped, "{text}");
    assert_eq!(text.lines().last(), Some(REMOVED), "{text}");
    assert_eq!(devices_left(&env, purrdr_relay_cli::DEVICE_NAME), 0);
}

#[tokio::test]
async fn a_removal_that_cannot_be_done_says_how_to_do_it_by_hand_and_a_second_stop_leaves_at_once() {
    let env = Env::start().await;
    let mut approver = Approver::connect(&env.service).await;
    let mut tool = Tool::start(&env, true).await;
    tool.approve(&mut approver).await;
    tool.shows("Press Enter to list the chats again").await;
    let Env {
        service,
        relay,
        connection,
        client,
        herdr,
        directory,
    } = env;
    let store_path = service.state_path.clone();
    drop(service);
    tool.stop.send(()).await.unwrap();
    tool.shows("Removing this device").await;
    tool.stop.send(()).await.unwrap();
    let (outcome, text) = within(tool.running).await.unwrap();
    assert_eq!(outcome, Outcome::Stopped, "{text}");
    assert!(text.contains("purrdr devices") && text.contains("purrdr revoke"), "{text}");
    assert!(!text.contains(REMOVED), "{text}");
    drop((store_path, relay, connection, client, herdr, directory));
}

const OLD_HOST_CODE: &str = "042815";

/// 還不會交換亂數的舊主機:收到配對請求就給自己產生的驗證碼。之後收到的訊息交給測試。
struct OldHost {
    after_the_code: tokio::sync::mpsc::UnboundedSender<Frame>,
}

impl Connector for OldHost {
    fn connect(&self, _: Dial) -> BoxFuture<'_, Result<Wire, DialError>> {
        let (to_client, incoming) = tokio::sync::mpsc::channel(8);
        let (outgoing, from_client) = tokio::sync::mpsc::channel(8);
        let (to_relay, mut from_host) = tokio::sync::mpsc::channel(8);
        let received = self.after_the_code.clone();
        tokio::spawn(async move {
            to_client.send(Incoming::Text(r#"{"type":"peer","state":"up"}"#.to_owned())).await.unwrap();
            while let Some(message) = from_host.recv().await {
                let _ = to_client.send(Incoming::Binary(message)).await;
            }
        });
        tokio::spawn(async move {
            let bytes = ByteChannel {
                incoming: from_client,
                outgoing: to_relay,
                pairing_only: true,
            };
            let Some(Established::Pairing { mut link, .. }) = handshake::handshake(HOST_SECRET)(bytes).await else {
                panic!("應該送配對請求");
            };
            let pending = PairingStatus::Pending {
                verification_code: OLD_HOST_CODE.to_owned(),
                expires_at: "2026-12-07T10:10:00Z".to_owned(),
                approval_id: None,
            };
            link.outgoing.send(Frame::PairingStatus(pending)).await.unwrap();
            while let Some(frame) = link.incoming.recv().await {
                received.send(frame).unwrap();
            }
        });
        Box::pin(async move { Ok(Wire { incoming, outgoing }) })
    }
}

#[tokio::test]
async fn the_tool_stops_at_a_host_without_the_nonce_exchange_and_says_to_update_it() {
    let (after_the_code, mut received) = tokio::sync::mpsc::unbounded_channel();
    let client = Client::with_connector(Arc::new(OldHost { after_the_code }));
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(HOST_SECRET)).to_bytes();
    let link = pair_link("purrdr", "", "K7QM-2XPA", Some((KEY, &host_fingerprint(&public), "https://relay.example", KEY)));
    let (lines, _shown) = tokio::sync::mpsc::unbounded_channel();
    let mut screen = Screen { text: String::new(), lines };
    let (_stop, stop) = tokio::sync::mpsc::channel(1);
    let controls = Controls { stop, list_again: None };

    let outcome = within(purrdr_relay_cli::pair_and_list_chats(&client, &link, &mut screen, controls)).await;

    assert_eq!(outcome, Outcome::Failed);
    let update = Error::HostUpdateRequired.to_string();
    assert_eq!(screen.text.lines().skip(1).collect::<Vec<_>>(), [update.as_str()]);
    assert!(update.contains("purrdr update"));
    assert!(!screen.text.contains(OLD_HOST_CODE), "{}", screen.text);
    drop(client);
    assert!(within(received.recv()).await.is_none(), "收到舊主機的碼之後什麼都不送");
}

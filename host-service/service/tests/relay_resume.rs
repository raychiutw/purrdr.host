//! 中繼通道的接回與序號補送(raychiutw/purrdr.host#220、ADR-0029),端對端:主機端是真的握手層與 session 層,
//! app 端是 `support::relay_app` 照規格獨立寫的一份,中間的中繼服務是行程內的假 relay。時間用 tokio 的暫停時鐘。

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::relay::handshake;
use purrdr_host_service::relay::resume::ReplaySettings;
use purrdr_host_service::relay::session::Accept;
use purrdr_host_service::relay::{Pairing, PairingStore, RelayControl, RelayKey};
use purrdr_host_service::service_log::ServiceLog;
use purrdr_host_service::transport::{Channel, InboundFrame, OutboundFrame};
use serde_json::{Value, json};
use support::fake_relay::{FakeConnection, FakeRelay, settle};
use support::relay_app::{App, AppChannel, SUITE, fingerprint};
use tempfile::TempDir;
use tokio::sync::{Semaphore, mpsc};
use x25519_dalek::{PublicKey, StaticSecret};

const HOST_SECRET: [u8; 32] = [0x42; 32];
const TOKEN: &str = "device-token-for-tests";
const OTHER_TOKEN: &str = "another-device-token";

const A: [u8; 16] = [0xa; 16];
const B: [u8; 16] = [0xb; 16];
const C: [u8; 16] = [0xc; 16];
const D: [u8; 16] = [0xd; 16];
const S1: [u8; 16] = [1; 16];
const S2: [u8; 16] = [2; 16];
const S3: [u8; 16] = [3; 16];
const S4: [u8; 16] = [4; 16];

struct Env {
    relay: FakeRelay,
    host_public: [u8; 32],
    /// 叫第一個 `serve` 主動送一則訊息(模擬斷線期間主機端產生的輸出)。
    pushes: mpsc::Sender<String>,
    /// `serve` 收到的文字(去重後)。
    seen: Arc<Mutex<Vec<String>>>,
    started: Arc<AtomicUsize>,
    ended: Arc<AtomicUsize>,
    directory: TempDir,
    _control: RelayControl,
}

async fn setup(replay: ReplaySettings) -> Env {
    setup_with(replay, None).await
}

/// `gate` 有值時,`serve` 先等 gate 放行才開始讀(模擬處理端卡住、不讀收件佇列)。
async fn setup_with(replay: ReplaySettings, gate: Option<Arc<Semaphore>>) -> Env {
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path())
        .save(&Pairing {
            key: RelayKey::parse(&"ab".repeat(32)).unwrap(),
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
            relay_endpoint: "wss://relay.example".to_owned(),
        })
        .unwrap();
    let relay = FakeRelay::new();
    let (pushes, push_receiver) = mpsc::channel::<String>(256);
    let first_push_receiver = Arc::new(Mutex::new(Some(push_receiver)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicUsize::new(0));
    let ended = Arc::new(AtomicUsize::new(0));
    let accept: Accept = {
        let (seen, started, ended) = (seen.clone(), started.clone(), ended.clone());
        Arc::new(move |mut channel: Channel, _token: Option<String>| {
            started.fetch_add(1, Ordering::SeqCst);
            let mut push = first_push_receiver.lock().unwrap().take();
            let (seen, ended) = (seen.clone(), ended.clone());
            let gate = gate.clone();
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                loop {
                    tokio::select! {
                        frame = channel.incoming.next() => match frame {
                            Some(InboundFrame::Text(text)) => {
                                seen.lock().unwrap().push(text.clone());
                                let _ = channel.outgoing.send(OutboundFrame::Text(format!("echo:{text}"))).await;
                            }
                            Some(_) => {}
                            None => break,
                        },
                        message = async {
                            match &mut push {
                                Some(receiver) => receiver.recv().await,
                                None => std::future::pending().await,
                            }
                        } => match message {
                            Some(message) => {
                                let _ = channel.outgoing.send(OutboundFrame::Text(message)).await;
                            }
                            None => push = None,
                        },
                    }
                }
                ended.fetch_add(1, Ordering::SeqCst);
            })
        })
    };
    let control = RelayControl::new(directory.path(), true);
    control.spawn_with_replay(
        relay.backend(),
        handshake::handshake(HOST_SECRET),
        accept,
        ServiceLog::under(directory.path()),
        replay,
    );
    Env {
        relay,
        host_public: PublicKey::from(&StaticSecret::from(HOST_SECRET)).to_bytes(),
        pushes,
        seen,
        started,
        ended,
        directory,
        _control: control,
    }
}

/// 主機送給 `id` 的下一筆資料。送給已經離開的連線 id 的殘留資料略過(真的中繼服務不會再轉送給已離開的 app)。
async fn from_host(connection: &FakeConnection, id: [u8; 16]) -> Vec<u8> {
    loop {
        let (from, bytes) = tokio::time::timeout(Duration::from_secs(10), connection.app_receives())
            .await
            .expect("等主機回應逾時");
        if from == id {
            return bytes;
        }
    }
}

/// 以 `session` 這個 session id 連上並握手、送權杖與接回請求;回加密通道與主機的接回回覆(種類 7 的 JSON)。
async fn open_app(env: &Env, connection: &FakeConnection, id: [u8; 16], token: &str, session: [u8; 16], last_received: u64) -> (AppChannel, Value) {
    open_app_with(env, connection, id, token, session, last_received, false).await
}

/// 同 `open_app`;`ping_before_resume` 為真時,在權杖與接回請求之間先送一個 ping,並確認主機回了 pong。
async fn open_app_with(
    env: &Env,
    connection: &FakeConnection,
    id: [u8; 16],
    token: &str,
    session: [u8; 16],
    last_received: u64,
    ping_before_resume: bool,
) -> (AppChannel, Value) {
    let app = App::from_seed([id[0]; 64]);
    // 真的 app 每次連線是新的連線 id;測試重用 id 時先讓上一次離開。
    connection.app_down(id).await;
    connection.app_up(id).await;
    connection.app_sends(id, app.hello(1, &[SUITE]).as_bytes()).await;
    let reply = String::from_utf8(from_host(connection, id).await).unwrap();
    let handshake = app.answer(&[SUITE], &reply, &fingerprint(&env.host_public), None).expect("握手成功");
    connection.app_sends(id, &handshake.noise_message_1).await;
    let message_2 = from_host(connection, id).await;
    let (mut channel, _) = handshake.finish(&message_2).unwrap();
    connection.app_sends(id, &channel.auth(token)).await;
    if ping_before_resume {
        connection.app_sends(id, &channel.ping()).await;
        let (kind, _) = channel.open(&from_host(connection, id).await).unwrap();
        assert_eq!(kind, 3, "主機對 ping 回 pong");
    }
    connection.app_sends(id, &channel.resume_request(session, last_received)).await;
    let (kind, content) = channel.open(&from_host(connection, id).await).unwrap();
    assert_eq!(kind, 7, "接回回覆");
    (channel, serde_json::from_slice(&content).unwrap())
}

/// 主機送來的下一則有序號訊息(跳過 ack);同一則訊息每一段的序號必須相同。
async fn next_message(connection: &FakeConnection, id: [u8; 16], channel: &mut AppChannel) -> (u64, String) {
    let mut seq = None;
    let mut text = Vec::new();
    loop {
        let (kind, content) = channel.open(&from_host(connection, id).await).unwrap();
        match kind {
            10 => {}
            8 | 9 => {
                let this = u64::from_be_bytes(content[..8].try_into().unwrap());
                assert_eq!(*seq.get_or_insert(this), this, "同一則訊息的每一段序號相同");
                text.extend_from_slice(&content[8..]);
                if kind == 9 {
                    return (this, String::from_utf8(text).unwrap());
                }
            }
            other => panic!("不該收到種類 {other}"),
        }
    }
}

async fn app_says(connection: &FakeConnection, id: [u8; 16], channel: &mut AppChannel, seq: u64, text: &str) {
    connection.app_sends(id, &channel.sequenced(seq, text)).await;
}

async fn push(env: &Env, text: &str) {
    env.pushes.send(text.to_owned()).await.unwrap();
    settle().await;
}

fn reply(resumed: bool, last_received_seq: u64) -> Value {
    json!({ "v": 1, "resumed": resumed, "last_received_seq": last_received_seq })
}

/// 推進虛擬時間(以 1 秒為單位,每步都讓其他 task 跑完)。
async fn advance(duration: Duration) {
    settle().await;
    for _ in 0..duration.as_secs() {
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
    }
}

fn all_files_text(directory: &std::path::Path) -> String {
    fn walk(directory: &std::path::Path, text: &mut String) {
        for entry in std::fs::read_dir(directory).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, text);
            } else if !path.file_name().is_some_and(|name| name == "relay-pairing.json") {
                text.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    let mut text = String::new();
    walk(directory, &mut text);
    text
}

#[tokio::test(start_paused = true)]
async fn a_new_session_is_not_a_resume_and_numbers_both_directions_from_one() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, answer) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    assert_eq!(answer, reply(false, 0));

    app_says(&connection, A, &mut app, 1, "hi").await;
    assert_eq!(next_message(&connection, A, &mut app).await, (1, "echo:hi".to_owned()));
    app_says(&connection, A, &mut app, 2, "again").await;
    assert_eq!(next_message(&connection, A, &mut app).await, (2, "echo:again".to_owned()));
    assert_eq!(*env.seen.lock().unwrap(), ["hi", "again"]);
}

#[tokio::test(start_paused = true)]
async fn after_a_reconnect_what_was_missed_is_replayed_with_the_original_sequence_numbers() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    push(&env, "m1").await;
    assert_eq!(next_message(&first, A, &mut app).await, (1, "m1".to_owned()));
    app_says(&first, A, &mut app, 1, "hi").await;
    assert_eq!(next_message(&first, A, &mut app).await, (2, "echo:hi".to_owned()));

    // app 這一側的連線斷了;主機的 `serve` 還在,期間產生的輸出進重送緩衝。
    first.app_down(A).await;
    settle().await;
    push(&env, "m3").await;
    push(&env, "m4").await;
    assert_eq!(env.ended.load(Ordering::SeqCst), 0, "斷線期間 serve 與訂閱照舊活著");

    // 重連:新的連線 id、新的握手,同一個 session id;app 收到 seq 2 為止。
    let (mut app, answer) = open_app(&env, &first, B, TOKEN, S1, 2).await;
    assert_eq!(answer, reply(true, 1), "主機收到 app 的第 1 則");
    assert_eq!(next_message(&first, B, &mut app).await, (3, "m3".to_owned()));
    assert_eq!(next_message(&first, B, &mut app).await, (4, "m4".to_owned()));

    // 接回之後照常運作,序號接續。
    push(&env, "m5").await;
    assert_eq!(next_message(&first, B, &mut app).await, (5, "m5".to_owned()));
    app_says(&first, B, &mut app, 2, "later").await;
    assert_eq!(next_message(&first, B, &mut app).await, (6, "echo:later".to_owned()));
    assert_eq!(env.started.load(Ordering::SeqCst), 1, "整段期間只有同一個 serve");
}

#[tokio::test(start_paused = true)]
async fn a_ping_between_the_token_and_the_resume_request_does_not_make_the_app_look_old() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, answer) = open_app_with(&env, &connection, A, TOKEN, S1, 0, true).await;
    assert_eq!(answer, reply(false, 0), "仍然走接回協商");
    app_says(&connection, A, &mut app, 1, "hi").await;
    assert_eq!(next_message(&connection, A, &mut app).await, (1, "echo:hi".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_host_that_cannot_keep_up_keeps_the_session_and_only_counts_what_it_took() {
    let gate = Arc::new(Semaphore::new(0));
    let env = setup_with(ReplaySettings::default(), Some(gate.clone())).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    // serve 卡住不讀:收件佇列(64 則)滿了之後,app 還繼續送。
    for seq in 1..=100 {
        app_says(&connection, A, &mut app, seq, &format!("m{seq}")).await;
        // 一則一則送,讓主機這一側的收件層來得及消化,卡的只有交給 serve 的那個佇列。
        settle().await;
    }
    assert_eq!(env.ended.load(Ordering::SeqCst), 0, "佇列滿不結束 session 與 serve");

    gate.add_permits(1);
    settle().await;
    let (mut app, answer) = open_app(&env, &connection, B, TOKEN, S1, 0).await;
    assert_eq!(answer, reply(true, 64), "只算主機實際收下的");
    // app 把其餘的重送,一則都不漏。
    for seq in 65..=100 {
        app_says(&connection, B, &mut app, seq, &format!("m{seq}")).await;
    }
    settle().await;
    let expected: Vec<String> = (1..=100).map(|seq| format!("m{seq}")).collect();
    assert_eq!(*env.seen.lock().unwrap(), expected);
    assert_eq!(env.started.load(Ordering::SeqCst), 1);
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_message_the_app_resends_after_a_reconnect_is_delivered_only_once() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    app_says(&first, A, &mut app, 1, "once").await;
    assert_eq!(next_message(&first, A, &mut app).await, (1, "echo:once".to_owned()));
    first.app_down(A).await;
    settle().await;

    let (mut app, answer) = open_app(&env, &first, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 1));
    // app 不確定主機收到了沒,依規則重送:同一個序號。主機丟掉它,後面的新訊息照收。
    app_says(&first, B, &mut app, 1, "once").await;
    app_says(&first, B, &mut app, 2, "next").await;
    assert_eq!(next_message(&first, B, &mut app).await, (2, "echo:next".to_owned()));
    assert_eq!(*env.seen.lock().unwrap(), ["once", "next"], "重送的沒有被處理第二次");
}

#[tokio::test(start_paused = true)]
async fn messages_pushed_while_the_connection_drops_arrive_complete_and_in_order() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    for number in 1..=10 {
        push(&env, &format!("m{number}")).await;
    }
    let mut received = Vec::new();
    for _ in 0..4 {
        received.push(next_message(&first, A, &mut app).await.0);
    }
    first.app_down(A).await;
    settle().await;
    for number in 11..=30 {
        push(&env, &format!("m{number}")).await;
    }
    let (mut app, answer) = open_app(&env, &first, B, TOKEN, S1, 4).await;
    assert_eq!(answer, reply(true, 0));
    for _ in 5..=30 {
        received.push(next_message(&first, B, &mut app).await.0);
    }
    assert_eq!(received, (1..=30).collect::<Vec<u64>>(), "不漏、不重複、順序不變");
}

#[tokio::test(start_paused = true)]
async fn a_host_side_relay_reconnect_keeps_the_sessions_too() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    push(&env, "m1").await;
    assert_eq!(next_message(&first, A, &mut app).await, (1, "m1".to_owned()));

    // 平台回收:主機與 app 同時斷;主機退避後重連到新的中繼連線。
    first.close(Some(1006)).await;
    settle().await;
    push(&env, "m2").await;
    advance(Duration::from_secs(3)).await;
    let second = env.relay.wait_for_connection(2).await;

    let (mut app, answer) = open_app(&env, &second, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 0));
    assert_eq!(next_message(&second, B, &mut app).await, (2, "m2".to_owned()));
    assert_eq!(env.started.load(Ordering::SeqCst), 1);
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_session_id_the_host_does_not_know_starts_a_new_session() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    // app 以為在接回(last_received 3),但主機不認得這個 session(例如主機服務重啟過)。
    let (mut app, answer) = open_app(&env, &connection, A, TOKEN, S1, 3).await;
    assert_eq!(answer, reply(false, 0));
    app_says(&connection, A, &mut app, 1, "fresh").await;
    assert_eq!(next_message(&connection, A, &mut app).await, (1, "echo:fresh".to_owned()), "序號從 1 重來");
}

#[tokio::test(start_paused = true)]
async fn another_device_cannot_take_over_a_session_even_with_the_same_id() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    push(&env, "secret for the first device").await;
    assert_eq!(next_message(&connection, A, &mut app).await.0, 1);
    connection.app_down(A).await;
    settle().await;
    push(&env, "still secret").await;

    let (mut other, answer) = open_app(&env, &connection, B, OTHER_TOKEN, S1, 1).await;
    assert_eq!(answer, reply(false, 0), "裝置權杖不同就不是同一個 session");
    app_says(&connection, B, &mut other, 1, "mine").await;
    assert_eq!(
        next_message(&connection, B, &mut other).await,
        (1, "echo:mine".to_owned()),
        "沒有收到別人的輸出"
    );

    // 原本的裝置還接得回自己的。
    connection.app_down(B).await;
    settle().await;
    let (mut app, answer) = open_app(&env, &connection, C, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 0));
    assert_eq!(next_message(&connection, C, &mut app).await, (2, "still secret".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn when_the_buffer_no_longer_covers_the_gap_the_host_asks_for_a_resync() {
    let env = setup(ReplaySettings {
        frames: 2,
        ..ReplaySettings::default()
    })
    .await;
    let connection = env.relay.wait_for_connection(1).await;
    let (_app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    connection.app_down(A).await;
    settle().await;
    for number in 1..=4 {
        push(&env, &format!("m{number}")).await;
    }
    // 緩衝只留最後 2 則(3、4),app 一則都沒收到(要從 1 補送):補不回來。
    let (mut app, answer) = open_app(&env, &connection, B, TOKEN, S1, 0).await;
    assert_eq!(answer, reply(false, 0));
    assert_eq!(env.ended.load(Ordering::SeqCst), 1, "原本保留的 serve 結束");
    // 新 session 不卡住:序號從 1 起。
    app_says(&connection, B, &mut app, 1, "after resync").await;
    assert_eq!(next_message(&connection, B, &mut app).await, (1, "echo:after resync".to_owned()));
    assert_eq!(env.started.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_session_expires_after_the_retention_and_its_serve_ends() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (_app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    connection.app_down(A).await;
    advance(Duration::from_secs(20)).await;
    assert_eq!(env.ended.load(Ordering::SeqCst), 0, "保留時間內 serve 不結束");

    advance(Duration::from_secs(15)).await;
    assert_eq!(env.ended.load(Ordering::SeqCst), 1, "過了 30 秒 session 與 serve 一起結束");
    let (_app, answer) = open_app(&env, &connection, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(false, 0));
}

#[tokio::test(start_paused = true)]
async fn at_most_three_sessions_wait_for_a_resume_and_the_oldest_goes_first() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let mut apps = Vec::new();
    for (id, session) in [(A, S1), (B, S2), (C, S3)] {
        apps.push(open_app(&env, &connection, id, TOKEN, session, 0).await.0);
    }
    for id in [A, B, C] {
        connection.app_down(id).await;
        settle().await;
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);

    // 第 4 個 session 連上又離開:等待接回的變成 4 個,最舊的(S1)結束。
    let (_fourth, _) = open_app(&env, &connection, D, TOKEN, S4, 0).await;
    connection.app_down(D).await;
    settle().await;
    assert_eq!(env.ended.load(Ordering::SeqCst), 1);

    let (_, first) = open_app(&env, &connection, A, TOKEN, S1, 1).await;
    assert_eq!(first, reply(false, 0), "最舊的已經被淘汰");
    let (_, second) = open_app(&env, &connection, B, TOKEN, S2, 0).await;
    assert_eq!(second, reply(true, 0), "其他的還在");
}

#[tokio::test(start_paused = true)]
async fn a_resume_request_with_an_unknown_version_gets_an_explicit_error_and_no_session() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let app = App::from_seed([A[0]; 64]);
    connection.app_up(A).await;
    connection.app_sends(A, app.hello(1, &[SUITE]).as_bytes()).await;
    let host_reply = String::from_utf8(from_host(&connection, A).await).unwrap();
    let handshake = app.answer(&[SUITE], &host_reply, &fingerprint(&env.host_public), None).unwrap();
    connection.app_sends(A, &handshake.noise_message_1).await;
    let (mut channel, _) = handshake.finish(&from_host(&connection, A).await).unwrap();
    connection.app_sends(A, &channel.auth(TOKEN)).await;
    connection
        .app_sends(
            A,
            &channel.resume_request_raw(r#"{"v":2,"session_id":"01010101010101010101010101010101","last_received_seq":0}"#),
        )
        .await;
    let (kind, content) = channel.open(&from_host(&connection, A).await).unwrap();
    assert_eq!(kind, 7);
    let answer: Value = serde_json::from_slice(&content).unwrap();
    assert_eq!(answer["error"]["code"], "relay_unsupported_version");
    settle().await;
    assert_eq!(env.started.load(Ordering::SeqCst), 0, "沒有開任何 session");
}

#[tokio::test(start_paused = true)]
async fn a_skipped_sequence_number_drops_that_channel_but_keeps_the_session_for_a_resume() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    app_says(&connection, A, &mut app, 1, "one").await;
    assert_eq!(next_message(&connection, A, &mut app).await.0, 1);
    app_says(&connection, A, &mut app, 3, "skipped two").await;
    settle().await;
    assert_eq!(*env.seen.lock().unwrap(), ["one"], "跳號的那則沒有交給處理端");
    assert_eq!(env.ended.load(Ordering::SeqCst), 0, "session 還在等接回");

    let (_app, answer) = open_app(&env, &connection, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 1));
}

#[tokio::test(start_paused = true)]
async fn plain_text_after_the_resume_negotiation_is_a_protocol_error_that_keeps_the_session() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    connection.app_sends(A, &app.text("no sequence number")).await;
    settle().await;
    assert!(env.seen.lock().unwrap().is_empty());
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);

    let (_app, answer) = open_app(&env, &connection, B, TOKEN, S1, 0).await;
    assert_eq!(answer, reply(true, 0));
}

#[tokio::test(start_paused = true)]
async fn long_messages_are_split_and_keep_one_sequence_number_in_both_directions() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    let long = "x".repeat(150_000);
    push(&env, &long).await;
    let (seq, text) = next_message(&connection, A, &mut app).await;
    assert_eq!((seq, text.len()), (1, 150_000));

    for part in app.sequenced_in_parts(1, &long, 60_000) {
        connection.app_sends(A, &part).await;
    }
    let (seq, text) = next_message(&connection, A, &mut app).await;
    assert_eq!((seq, text.len()), (2, 150_000 + "echo:".len()));
    assert_eq!(env.seen.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_host_acknowledges_what_it_received_so_the_app_can_drop_its_buffer() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    for seq in 1..=3 {
        app_says(&connection, A, &mut app, seq, "x").await;
        assert_eq!(next_message(&connection, A, &mut app).await.0, seq);
    }
    advance(Duration::from_secs(2)).await;
    let (kind, content) = app.open(&from_host(&connection, A).await).unwrap();
    assert_eq!((kind, u64::from_be_bytes(content[..8].try_into().unwrap())), (10, 3));
}

#[tokio::test(start_paused = true)]
async fn logs_never_contain_session_ids_or_message_content() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    app_says(&connection, A, &mut app, 1, "chat content").await;
    next_message(&connection, A, &mut app).await;
    connection.app_down(A).await;
    settle().await;
    push(&env, "secret output").await;
    let (_app, answer) = open_app(&env, &connection, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 1));
    advance(Duration::from_secs(1)).await;

    let text = all_files_text(env.directory.path());
    assert!(text.contains("relay app resumed: replayed 1 messages"), "log 有記接回與補送則數:{text}");
    for secret in ["01010101010101010101010101010101", "chat content", "secret output", TOKEN] {
        assert!(!text.contains(secret), "log 不能含 {secret}:{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_same_pairing_resent_while_waiting_keeps_the_sessions() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    push(&env, "m1").await;
    assert_eq!(next_message(&first, A, &mut app).await, (1, "m1".to_owned()));

    // 連線斷了、主機在退避等待時,app 重送同一份配對(內容沒變):只是叫監督者馬上重連,不是換了配對。
    first.close(Some(1006)).await;
    settle().await;
    push(&env, "m2").await;
    env._control.pairing_changed();
    advance(Duration::from_secs(3)).await;
    let second = env.relay.wait_for_connection(2).await;

    let (mut app, answer) = open_app(&env, &second, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 0), "配對沒變:保留中的 session 要能接回");
    assert_eq!(next_message(&second, B, &mut app).await, (2, "m2".to_owned()));
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_replaced_pairing_ends_the_waiting_sessions() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (_app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    first.close(Some(1006)).await;
    settle().await;

    PairingStore::new(env.directory.path())
        .save(&Pairing {
            key: RelayKey::parse(&"cd".repeat(32)).unwrap(),
            ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
            relay_endpoint: "wss://relay.example".to_owned(),
        })
        .unwrap();
    env._control.pairing_changed();
    advance(Duration::from_secs(3)).await;
    let second = env.relay.wait_for_connection(2).await;

    let (_app, answer) = open_app(&env, &second, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(false, 0), "換了配對:舊的 session 不能接回");
    assert_eq!(env.ended.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_transient_pairing_file_read_error_does_not_look_like_the_pairing_being_removed() {
    let env = setup(ReplaySettings::default()).await;
    let first = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &first, A, TOKEN, S1, 0).await;
    push(&env, "m1").await;
    assert_eq!(next_message(&first, A, &mut app).await, (1, "m1".to_owned()));

    // 配對檔暫時讀不出來(例如另一個程序正在改寫):輪詢讀到錯誤時,維持原本的連線與 session。
    let path = env.directory.path().join("relay-pairing.json");
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{ not json").unwrap();
    advance(Duration::from_secs(25)).await;
    std::fs::write(&path, &good).unwrap();
    advance(Duration::from_secs(12)).await;
    assert_eq!(env.relay.connection_count(), 1, "沒有因為讀檔錯誤而重連");

    first.close(Some(1006)).await;
    settle().await;
    advance(Duration::from_secs(3)).await;
    let second = env.relay.wait_for_connection(2).await;
    let (_app, answer) = open_app(&env, &second, B, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 0), "session 還在");
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);
}

/// 重新同步的 log 行(只留原因碼那段,方便逐一比對)。
fn resync_reasons(env: &Env) -> Vec<String> {
    all_files_text(env.directory.path())
        .lines()
        .filter_map(|line| line.split_once("relay app resync required: ").map(|(_, reason)| reason.to_owned()))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_resync_log_says_why_the_session_could_not_be_resumed() {
    // 主機不認得這個 session。
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    open_app(&env, &connection, A, TOKEN, S1, 3).await;
    assert_eq!(resync_reasons(&env), ["reason=unknown_session"]);

    // 全新的 session(last_received 是 0)不是重新同步,不記。
    open_app(&env, &connection, B, TOKEN, S2, 0).await;
    assert_eq!(resync_reasons(&env), ["reason=unknown_session"]);

    // 同一個 session id、別的裝置權杖。
    open_app(&env, &connection, C, OTHER_TOKEN, S2, 1).await;
    assert_eq!(resync_reasons(&env), ["reason=unknown_session", "reason=token_mismatch"]);
}

#[tokio::test(start_paused = true)]
async fn the_resync_log_names_a_buffer_gap() {
    let env = setup(ReplaySettings {
        frames: 2,
        ..ReplaySettings::default()
    })
    .await;
    let connection = env.relay.wait_for_connection(1).await;
    let (_app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    connection.app_down(A).await;
    settle().await;
    for number in 1..=4 {
        push(&env, &format!("m{number}")).await;
    }

    open_app(&env, &connection, B, TOKEN, S1, 0).await;

    assert_eq!(resync_reasons(&env), ["reason=buffer_gap"]);
    let text = all_files_text(env.directory.path());
    for secret in [TOKEN, "m1", "01010101010101010101010101010101"] {
        assert!(!text.contains(secret), "log 不能含 {secret}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_duplicate_frame_needs_no_queue_slot_so_a_full_queue_does_not_detach_the_app() {
    let gate = Arc::new(Semaphore::new(0));
    let env = setup_with(ReplaySettings::default(), Some(gate)).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    // serve 卡住不讀:剛好把 64 格的收件佇列塞滿。
    for seq in 1..=64 {
        app_says(&connection, A, &mut app, seq, &format!("m{seq}")).await;
        settle().await;
    }

    // 已經收過的序號又來一次(app 保守重送):會被丟掉,不需要佇列名額,不能因此當成主機忙而斷開。
    app_says(&connection, A, &mut app, 3, "m3").await;
    settle().await;

    let text = all_files_text(env.directory.path());
    assert!(!text.contains("relay app detached"), "重複的框不該讓 app 被斷開:{text}");
}

/// 特性測試(描述實際行為,ADR-0029「名額」與「半開連線占名額」):名額在中繼服務的 `app up` 那一刻就檢查,
/// 此時還不知道這條連線是不是接回;已有 3 個連線時,接回請求也一樣被拒絕(明文 `relay_device_limit`),
/// 舊連線的 `down` 到了之後再試就接得回,等待中的 session 沒有被動到。
#[tokio::test(start_paused = true)]
async fn a_resume_is_refused_at_app_up_when_three_connections_are_already_counted_and_works_after_a_down() {
    let env = setup(ReplaySettings::default()).await;
    let connection = env.relay.wait_for_connection(1).await;
    let (mut app, _) = open_app(&env, &connection, A, TOKEN, S1, 0).await;
    push(&env, "m1").await;
    assert_eq!(next_message(&connection, A, &mut app).await, (1, "m1".to_owned()));
    // A 的連線還算在名額裡(中繼服務還沒送 down):再加上 B、C 就滿 3 個。
    let _b = open_app(&env, &connection, B, TOKEN, S2, 0).await;
    let _c = open_app(&env, &connection, C, TOKEN, S3, 0).await;

    // A 的重連(新的連線 id D)想接回 S1:名額已滿,在握手之前就被拒絕。
    connection.app_up(D).await;
    connection.app_sends(D, b"anything").await;
    let refused: Value = serde_json::from_slice(&from_host(&connection, D).await).unwrap();
    assert_eq!(refused["error"]["code"], "relay_device_limit", "{refused}");

    // 舊連線的 down 到了,再試就接得回(S1 一直都在)。
    connection.app_down(A).await;
    settle().await;
    connection.app_down(D).await;
    settle().await;
    let (mut app, answer) = open_app(&env, &connection, D, TOKEN, S1, 1).await;
    assert_eq!(answer, reply(true, 0));
    push(&env, "m2").await;
    assert_eq!(next_message(&connection, D, &mut app).await, (2, "m2".to_owned()));
    assert_eq!(env.started.load(Ordering::SeqCst), 3, "S1、S2、S3 各一個 serve,接回沒有多開");
    assert_eq!(env.ended.load(Ordering::SeqCst), 0);
}

//! 中繼模式(raychiutw/purrdr.host#219):對行程內的假 relay 測領憑證、連線、多 app、退避、ping 與不連線的情況。
//! 握手層(端對端加密)另案實作:這裡用不加密的直通當替身(第一則訊息是裝置權杖，之後每則是 JSON 文字)。
//! 時間用 tokio 的暫停時鐘，不真的等。

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::relay::session::{self, Accept};
use purrdr_host_service::relay::supervisor::{BACKOFF_MAX, LASTING_RETRY, MINIMUM_TICKET_LIFETIME, STABLE_AFTER};
use purrdr_host_service::relay::{ConnectError, Pairing, PairingStore, RelayControl, RelayKey, RelayState, Ticket, TicketError};
use purrdr_host_service::service_log::ServiceLog;
use purrdr_host_service::transport::{Channel, InboundFrame, OutboundFrame};
use support::fake_relay::{FakeConnection, FakeRelay, settle};
use tempfile::TempDir;
use tokio::time::Instant;

const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

fn pairing() -> Pairing {
    Pairing {
        key: RelayKey::parse(KEY).unwrap(),
        ticket_endpoint: "https://backend.example/v1/relay/host-ticket".to_owned(),
    }
}

/// 收到什麼就回 `echo:<原文>`;記下每條連線出示的裝置權杖。
fn echo_accept(tokens: Arc<Mutex<Vec<String>>>) -> Accept {
    Arc::new(move |mut channel: Channel, token: Option<String>| {
        tokens.lock().unwrap().push(token.unwrap_or_default());
        Box::pin(async move {
            while let Some(frame) = channel.incoming.next().await {
                if let InboundFrame::Text(text) = frame {
                    let _ = channel.outgoing.send(OutboundFrame::Text(format!("echo:{text}"))).await;
                }
            }
        })
    })
}

struct Harness {
    relay: FakeRelay,
    control: RelayControl,
    directory: TempDir,
    tokens: Arc<Mutex<Vec<String>>>,
    _task: tokio::task::JoinHandle<()>,
}

fn start(configured: bool) -> Harness {
    let directory = tempfile::tempdir().unwrap();
    if configured {
        PairingStore::new(directory.path()).save(&pairing()).unwrap();
    }
    let relay = FakeRelay::new();
    let control = RelayControl::new(directory.path(), true);
    let tokens = Arc::new(Mutex::new(Vec::new()));
    let task = control.spawn(
        relay.backend(),
        session::passthrough(),
        echo_accept(tokens.clone()),
        ServiceLog::under(directory.path()),
    );
    Harness {
        relay,
        control,
        directory,
        tokens,
        _task: task,
    }
}

/// 以 1 秒為單位推進虛擬時間，直到 `condition` 成立(最多 `limit`)。
async fn advance_until(limit: Duration, mut condition: impl FnMut() -> bool) {
    settle().await;
    let mut elapsed = Duration::ZERO;
    while !condition() {
        assert!(elapsed < limit, "等了 {limit:?} 條件仍不成立");
        tokio::time::advance(Duration::from_secs(1)).await;
        elapsed += Duration::from_secs(1);
        settle().await;
    }
}

/// 推進虛擬時間;離目標還遠時用大步(省時間)，最後 30 秒以 1 秒為單位，所以邊界判斷精準。
async fn advance(duration: Duration) {
    settle().await;
    let mut remaining = duration.as_secs();
    while remaining > 0 {
        let step = if remaining >= 60 { 10 } else { 1 };
        tokio::time::advance(Duration::from_secs(step)).await;
        remaining -= step;
        settle().await;
    }
}

const APP_A: [u8; 16] = [0xa; 16];
const APP_B: [u8; 16] = [0xb; 16];
const APP_C: [u8; 16] = [0xc; 16];
const APP_D: [u8; 16] = [0xd; 16];

async fn app_says(connection: &FakeConnection, id: [u8; 16], text: &str) {
    connection.app_sends(id, text.as_bytes()).await;
    settle().await;
}

async fn app_hears(connection: &FakeConnection) -> ([u8; 16], String) {
    let (id, payload) = connection.app_receives().await;
    (id, String::from_utf8(payload).unwrap())
}

#[tokio::test(start_paused = true)]
async fn no_pairing_means_no_outbound_connection_at_all() {
    let harness = start(false);
    advance(Duration::from_secs(3600)).await;

    assert_eq!(harness.relay.ticket_requests(), 0, "沒有中繼配對金鑰不能向後台領憑證");
    assert!(harness.relay.connect_attempts().is_empty(), "沒有中繼配對金鑰不能連中繼服務");
    assert_eq!(harness.control.status().state, RelayState::NotConfigured);
}

#[tokio::test(start_paused = true)]
async fn setting_the_pairing_later_connects_and_removing_it_disconnects() {
    let harness = start(false);
    advance(Duration::from_secs(30)).await;
    assert_eq!(harness.relay.ticket_requests(), 0);

    PairingStore::new(harness.directory.path()).save(&pairing()).unwrap();
    harness.control.pairing_changed();
    let connection = harness.relay.wait_for_connection(1).await;
    settle().await;
    assert_eq!(harness.control.status().state, RelayState::Connected);

    PairingStore::new(harness.directory.path()).remove().unwrap();
    harness.control.pairing_changed();
    settle().await;
    assert!(connection.host_gone(), "移除配對後要斷開中繼連線");
    assert_eq!(harness.control.status().state, RelayState::NotConfigured);
    let attempts = harness.relay.connect_attempts().len();
    advance(Duration::from_secs(600)).await;
    assert_eq!(harness.relay.connect_attempts().len(), attempts, "移除配對後不再重連");
}

#[tokio::test(start_paused = true)]
async fn a_malformed_pairing_file_is_treated_as_no_pairing() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("relay-pairing.json"), b"{not json").unwrap();
    let relay = FakeRelay::new();
    let control = RelayControl::new(directory.path(), true);
    let _task = control.spawn(
        relay.backend(),
        session::passthrough(),
        echo_accept(Arc::default()),
        ServiceLog::under(directory.path()),
    );
    advance(Duration::from_secs(60)).await;

    assert_eq!(relay.ticket_requests(), 0);
    assert_eq!(control.status().state, RelayState::NotConfigured);
}

#[tokio::test(start_paused = true)]
async fn each_ticket_error_code_is_reported_and_retried_slowly() {
    for (error, code) in [
        (TicketError::NotEnabled, "relay_not_enabled"),
        (TicketError::QuotaExhausted, "relay_quota_exhausted"),
        (TicketError::PairingInvalid, "relay_pairing_invalid"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        PairingStore::new(directory.path()).save(&pairing()).unwrap();
        let relay = FakeRelay::new();
        relay.script_ticket(Err(error));
        let control = RelayControl::new(directory.path(), true);
        let _task = control.spawn(
            relay.backend(),
            session::passthrough(),
            echo_accept(Arc::default()),
            ServiceLog::under(directory.path()),
        );
        settle().await;

        let status = control.status();
        assert_eq!(status.state, RelayState::Waiting, "{code}");
        assert_eq!(status.last_error, Some(code));
        assert!(relay.connect_attempts().is_empty(), "{code}:沒領到憑證就不連");
        // 這三種不會很快好:不用 30 秒的退避重打後台，改用長間隔。
        advance(LASTING_RETRY - Duration::from_secs(1)).await;
        assert_eq!(relay.ticket_requests(), 1, "{code}:長間隔內不重試");
        advance(Duration::from_secs(2)).await;
        assert_eq!(relay.ticket_requests(), 2, "{code}:長間隔後重試(並領到憑證、連上)");
        assert_eq!(relay.connect_attempts().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_ticket_about_to_expire_is_replaced_before_connecting() {
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path()).save(&pairing()).unwrap();
    let relay = FakeRelay::new();
    relay.script_ticket(Ok(Ticket::new("TICKET-SECRET-short", MINIMUM_TICKET_LIFETIME - Duration::from_secs(1))));
    let control = RelayControl::new(directory.path(), true);
    let _task = control.spawn(
        relay.backend(),
        session::passthrough(),
        echo_accept(Arc::default()),
        ServiceLog::under(directory.path()),
    );
    relay.wait_for_connection(1).await;

    assert_eq!(relay.ticket_requests(), 2, "快到期的憑證要重領");
    assert_eq!(relay.tokens_presented(), vec!["TICKET-SECRET-0".to_owned()], "連線用的是重領的新憑證");
}

#[tokio::test(start_paused = true)]
async fn reconnecting_fetches_a_fresh_ticket_every_time() {
    let harness = start(true);
    let first = harness.relay.wait_for_connection(1).await;
    first.close(None).await;
    advance_until(Duration::from_secs(10), || harness.relay.connection_count() == 2).await;

    assert_eq!(harness.relay.ticket_requests(), 2);
    assert_eq!(
        harness.relay.tokens_presented(),
        vec!["TICKET-SECRET-0".to_owned(), "TICKET-SECRET-1".to_owned()],
        "重連不能重用舊憑證"
    );
}

#[tokio::test(start_paused = true)]
async fn every_app_connection_is_served_independently_and_data_is_told_apart_by_id() {
    let harness = start(true);
    let connection = harness.relay.wait_for_connection(1).await;
    connection.app_up(APP_A).await;
    connection.app_up(APP_B).await;
    settle().await;

    app_says(&connection, APP_A, "token-a").await;
    app_says(&connection, APP_B, "token-b").await;
    app_says(&connection, APP_A, "from a").await;
    app_says(&connection, APP_B, "from b").await;

    let mut heard = vec![app_hears(&connection).await, app_hears(&connection).await];
    heard.sort();
    assert_eq!(heard, vec![(APP_A, "echo:from a".to_owned()), (APP_B, "echo:from b".to_owned())]);
    let mut tokens = harness.tokens.lock().unwrap().clone();
    tokens.sort();
    assert_eq!(tokens, vec!["token-a".to_owned(), "token-b".to_owned()], "每條連線各自出示自己的權杖");
    assert_eq!(harness.control.status().apps, 2);

    // A 離開不影響 B。
    connection.app_down(APP_A).await;
    settle().await;
    app_says(&connection, APP_B, "still here").await;
    assert_eq!(app_hears(&connection).await, (APP_B, "echo:still here".to_owned()));
    assert_eq!(harness.control.status().apps, 1);
}

#[tokio::test(start_paused = true)]
async fn at_most_three_apps_at_once_and_the_fourth_is_refused() {
    let harness = start(true);
    let connection = harness.relay.wait_for_connection(1).await;
    for id in [APP_A, APP_B, APP_C, APP_D] {
        connection.app_up(id).await;
    }
    settle().await;
    assert_eq!(harness.control.status().apps, 3);

    for (id, token) in [(APP_A, "a"), (APP_B, "b"), (APP_C, "c")] {
        app_says(&connection, id, token).await;
    }
    // 第 4 個:收到明確的錯誤碼，沒有被服務。
    app_says(&connection, APP_D, "d").await;
    let (id, reply) = app_hears(&connection).await;
    assert_eq!(id, APP_D);
    let reply: serde_json::Value = serde_json::from_str(&reply).unwrap_or_else(|error| panic!("明文錯誤要是合法 JSON:{error}:{reply}"));
    assert_eq!(reply["v"], 1);
    assert_eq!(reply["error"]["code"], "relay_device_limit");
    assert_eq!(harness.tokens.lock().unwrap().len(), 3);

    // 有人離開後，新的可以進來。
    connection.app_down(APP_A).await;
    connection.app_down(APP_D).await;
    settle().await;
    connection.app_up(APP_D).await;
    settle().await;
    app_says(&connection, APP_D, "d-again").await;
    app_says(&connection, APP_D, "hello").await;
    assert_eq!(app_hears(&connection).await, (APP_D, "echo:hello".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn reconnect_backs_off_exponentially_up_to_thirty_seconds() {
    let harness = start(true);
    for _ in 0..8 {
        harness.relay.script_connect(Err(ConnectError::Network));
    }
    advance_until(Duration::from_secs(600), || harness.relay.connect_attempts().len() >= 8).await;

    let attempts = harness.relay.connect_attempts();
    let gaps: Vec<u64> = attempts.windows(2).map(|pair| (pair[1] - pair[0]).as_secs()).collect();
    assert_eq!(gaps, vec![1, 2, 4, 8, 16, 30, 30]);
    assert_eq!(Duration::from_secs(*gaps.last().unwrap()), BACKOFF_MAX);
    assert_eq!(harness.relay.ticket_requests(), 8, "每次重連都重領憑證");
}

#[tokio::test(start_paused = true)]
async fn backoff_resets_after_a_stable_connection_but_not_after_a_short_one() {
    let harness = start(true);
    // 連線只撐 5 秒就被回收:退避不歸零，一次比一次久。
    let mut closed_at = Vec::new();
    for round in 1..=3 {
        let connection = harness.relay.wait_for_connection(round).await;
        settle().await;
        advance(Duration::from_secs(5)).await;
        closed_at.push(Instant::now());
        connection.close(None).await;
        advance_until(Duration::from_secs(60), || harness.relay.connection_count() == round + 1).await;
    }
    let attempts = harness.relay.connect_attempts();
    let waits: Vec<u64> = (1..=3).map(|index| (attempts[index] - closed_at[index - 1]).as_secs()).collect();
    assert_eq!(waits, vec![1, 2, 4], "短命的連線不能讓退避歸零");

    // 這次撐過穩定時間:退避歸零，下一次重連只等 1 秒。
    let connection = harness.relay.wait_for_connection(4).await;
    advance(STABLE_AFTER + Duration::from_secs(1)).await;
    let closed = Instant::now();
    connection.close(None).await;
    advance_until(Duration::from_secs(60), || harness.relay.connection_count() == 5).await;
    assert_eq!((harness.relay.connect_attempts()[4] - closed).as_secs(), 1);
}

#[tokio::test(start_paused = true)]
async fn quota_close_code_from_the_relay_means_a_long_wait_not_a_tight_loop() {
    let harness = start(true);
    let connection = harness.relay.wait_for_connection(1).await;
    connection.close(Some(4429)).await;
    settle().await;
    assert_eq!(harness.control.status().last_error, Some("relay_quota_exhausted"));

    advance(LASTING_RETRY - Duration::from_secs(5)).await;
    assert_eq!(harness.relay.connect_attempts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn protocol_ping_every_twenty_seconds_and_two_unanswered_pings_mean_disconnected() {
    // 有回 pong:連線一直在，每 20 秒一個 ping。
    let alive = start(true);
    let connection = alive.relay.wait_for_connection(1).await;
    advance(Duration::from_secs(19)).await;
    assert_eq!(connection.pings(), 0);
    advance(Duration::from_secs(2)).await;
    assert_eq!(connection.pings(), 1);
    advance(Duration::from_secs(200)).await;
    assert_eq!(connection.pings(), 11, "19+2+200=221 秒內每 20 秒一個");
    assert!(!connection.host_gone());
    assert_eq!(alive.relay.connect_attempts().len(), 1);

    // 都不回:第 3 個間隔(60 秒)判定斷線並重連。
    let silent = {
        let directory = tempfile::tempdir().unwrap();
        PairingStore::new(directory.path()).save(&pairing()).unwrap();
        let relay = FakeRelay::new();
        relay.set_auto_pong(false);
        let control = RelayControl::new(directory.path(), true);
        let task = control.spawn(
            relay.backend(),
            session::passthrough(),
            echo_accept(Arc::default()),
            ServiceLog::under(directory.path()),
        );
        (relay, control, task, directory)
    };
    let (relay, control, _task, _directory) = silent;
    let connection = relay.wait_for_connection(1).await;
    advance(Duration::from_secs(59)).await;
    assert!(!connection.host_gone(), "只漏一次 ping 不能斷線");
    assert_eq!(connection.pings(), 2);
    advance(Duration::from_secs(1)).await;
    assert!(connection.host_gone(), "連續 2 次沒回應判定斷線");
    assert_eq!(control.status().last_error, Some("relay_ping_timeout"));
    advance_until(Duration::from_secs(10), || relay.connection_count() == 2).await;
}

#[tokio::test(start_paused = true)]
async fn logs_and_audit_never_contain_tickets_keys_or_member_data() {
    let harness = start(true);
    harness.relay.script_ticket(Err(TicketError::PairingInvalid));
    advance(Duration::from_secs(5)).await;
    let connection = harness.relay.wait_for_connection(1).await;
    connection.app_up(APP_A).await;
    settle().await;
    app_says(&connection, APP_A, "device-token-secret").await;
    app_says(&connection, APP_A, "chat content").await;
    connection.close(Some(1006)).await;
    advance(Duration::from_secs(5)).await;

    let mut text = String::new();
    for entry in walk(harness.directory.path()) {
        if entry.file_name().is_some_and(|name| name == "relay-pairing.json") {
            continue;
        }
        text.push_str(&std::fs::read_to_string(&entry).unwrap_or_default());
    }
    assert!(text.contains("relay connected"), "log 有記連線狀態:{text}");
    for secret in ["TICKET-SECRET", KEY, "device-token-secret", "chat content", "backend.example", "relay.example"] {
        assert!(!text.contains(secret), "log 與稽核不能含 {secret}:{text}");
    }
    // Debug 輸出也不含憑證與金鑰。
    assert!(!format!("{:?}", Ticket::new("TICKET-SECRET-x", Duration::from_secs(1))).contains("TICKET-SECRET"));
    assert!(!format!("{:?}", pairing()).contains(KEY));
}

/// 不讀任何訊息的 accept(握手之後就卡住):用來讓這條連線的待處理佇列塞滿。
fn stuck_accept() -> Accept {
    Arc::new(|_channel: Channel, _token: Option<String>| Box::pin(std::future::pending::<()>()))
}

/// 一收到就結束的 accept(例如裝置被撤銷後主機這邊結束連線)。
fn finishing_accept(tokens: Arc<Mutex<Vec<String>>>) -> Accept {
    Arc::new(move |_channel: Channel, token: Option<String>| {
        tokens.lock().unwrap().push(token.unwrap_or_default());
        Box::pin(async {})
    })
}

fn start_with(accept: Accept) -> Harness {
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path()).save(&pairing()).unwrap();
    let relay = FakeRelay::new();
    let control = RelayControl::new(directory.path(), true);
    let tokens = Arc::new(Mutex::new(Vec::new()));
    let task = control.spawn(relay.backend(), session::passthrough(), accept, ServiceLog::under(directory.path()));
    Harness {
        relay,
        control,
        directory,
        tokens,
        _task: task,
    }
}

#[tokio::test(start_paused = true)]
async fn installing_the_same_pairing_again_retries_right_away_after_a_lasting_error() {
    let harness = start(true);
    harness.relay.script_ticket(Err(TicketError::NotEnabled));
    settle().await;
    assert_eq!(harness.control.status().state, RelayState::Waiting);
    assert_eq!(harness.relay.ticket_requests(), 1);

    // 營運者開通之後,使用者在 app 重新安裝同一份配對:協定說明是「重新配對」,不該還等 10 分鐘。
    harness.control.pairing_changed();
    settle().await;
    assert_eq!(harness.relay.ticket_requests(), 2, "同一份配對再裝一次要馬上重試");
    assert_eq!(harness.control.status().state, RelayState::Connected);
}

#[tokio::test(start_paused = true)]
async fn installing_the_same_pairing_again_does_not_drop_a_healthy_connection() {
    let harness = start(true);
    let connection = harness.relay.wait_for_connection(1).await;
    connection.app_up(APP_A).await;
    settle().await;

    harness.control.pairing_changed();
    settle().await;
    assert!(!connection.host_gone(), "連線正常時重裝同一份配對不能把 app 斷開");
    assert_eq!(harness.relay.connect_attempts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn removing_the_pairing_resets_the_connected_app_count() {
    let harness = start(true);
    let connection = harness.relay.wait_for_connection(1).await;
    for id in [APP_A, APP_B] {
        connection.app_up(id).await;
    }
    settle().await;
    assert_eq!(harness.control.status().apps, 2);

    PairingStore::new(harness.directory.path()).remove().unwrap();
    harness.control.pairing_changed();
    settle().await;
    let status = harness.control.status();
    assert_eq!((status.state, status.apps), (RelayState::NotConfigured, 0), "移除後不能還報著舊的 app 數");
}

#[tokio::test(start_paused = true)]
async fn an_app_that_cannot_keep_up_is_told_instead_of_being_dropped_silently() {
    let harness = start_with(stuck_accept());
    let connection = harness.relay.wait_for_connection(1).await;
    connection.app_up(APP_A).await;
    app_says(&connection, APP_A, "token").await;
    // accept 不讀訊息,待處理佇列會滿;滿了之後主機要明確告訴 app(明文錯誤),不是默默丟掉。
    for index in 0..200 {
        connection.app_sends(APP_A, format!("message-{index}").as_bytes()).await;
    }
    settle().await;
    let (id, reply) = tokio::time::timeout(Duration::from_secs(5), app_hears(&connection))
        .await
        .expect("app 要收到明確的錯誤,不是什麼都沒有");
    assert_eq!(id, APP_A);
    let reply: serde_json::Value = serde_json::from_str(&reply).unwrap_or_else(|error| panic!("{error}:{reply}"));
    assert_eq!(reply["error"]["code"], "relay_overloaded");
}

#[tokio::test(start_paused = true)]
async fn a_connection_the_host_has_finished_serving_frees_its_slot() {
    let tokens = Arc::new(Mutex::new(Vec::new()));
    let harness = start_with(finishing_accept(tokens.clone()));
    let connection = harness.relay.wait_for_connection(1).await;
    for id in [APP_A, APP_B, APP_C] {
        connection.app_up(id).await;
    }
    for (id, token) in [(APP_A, "a"), (APP_B, "b"), (APP_C, "c")] {
        app_says(&connection, id, token).await;
    }
    settle().await;
    // 三條都已服務完畢(例如裝置被撤銷):名額與回報的 app 數都要放掉,不能等中繼服務送 down。
    assert_eq!(harness.control.status().apps, 0);
    connection.app_up(APP_D).await;
    app_says(&connection, APP_D, "d").await;
    settle().await;
    assert_eq!(*tokens.lock().unwrap(), ["a", "b", "c", "d"], "第 4 個不該被當成超過上限");
}

fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn backend_replies_map_to_the_documented_ticket_errors() {
    use purrdr_host_service::relay::real::parse_reply;
    use std::time::SystemTime;
    let now = SystemTime::now();
    let error = |code: &str| format!(r#"{{"error":{{"code":"{code}","message":"x"}}}}"#);
    assert_eq!(parse_reply(403, &error("relay_not_enabled"), now).unwrap_err(), TicketError::NotEnabled);
    assert_eq!(parse_reply(429, &error("relay_quota_exhausted"), now).unwrap_err(), TicketError::QuotaExhausted);
    assert_eq!(parse_reply(401, &error("relay_pairing_invalid"), now).unwrap_err(), TicketError::PairingInvalid);
    assert_eq!(
        parse_reply(503, &error("relay_unavailable"), now).unwrap_err(),
        TicketError::Unavailable(Some(503))
    );
    assert_eq!(parse_reply(500, "<html>", now).unwrap_err(), TicketError::Unavailable(Some(500)));

    let expires = humantime::format_rfc3339_millis(now + Duration::from_secs(120)).to_string();
    let ticket = parse_reply(200, &format!(r#"{{"ticket":"TICKET-SECRET-z","expiresAt":"{expires}"}}"#), now).unwrap();
    assert_eq!(ticket.token(), "TICKET-SECRET-z");
    assert!(ticket.lifetime() > Duration::from_secs(119) && ticket.lifetime() <= Duration::from_secs(120));
    assert_eq!(parse_reply(200, "{}", now).unwrap_err(), TicketError::Unavailable(Some(200)));

    // 主機時鐘比後台快:剛發的憑證到期時間在「過去」。只是時鐘偏差,不能當成剩 0 秒(會立刻連續重領)。
    let past = humantime::format_rfc3339_millis(now - Duration::from_secs(300)).to_string();
    let skewed = parse_reply(200, &format!(r#"{{"ticket":"T","expiresAt":"{past}"}}"#), now).unwrap();
    assert!(skewed.lifetime() >= MINIMUM_TICKET_LIFETIME, "{:?}", skewed.lifetime());
}

fn ticket_reply(extra: &str) -> String {
    format!(r#"{{"ticket":"TICKET-SECRET-u","expiresAt":"2099-01-01T00:00:00Z"{extra}}}"#)
}

/// 假後台依序回這些 `relayUrl`(用真的 `parse_reply` 解析後台回應);之後回「合格」。
fn backend_replies(relay: &FakeRelay, urls: &[&str]) {
    use purrdr_host_service::relay::real::parse_reply;
    for url in urls {
        let extra = if url.is_empty() { String::new() } else { format!(r#","relayUrl":{url}"#) };
        relay.script_ticket(Ok(parse_reply(200, &ticket_reply(&extra), std::time::SystemTime::now()).unwrap()));
    }
}

fn all_text(directory: &std::path::Path) -> String {
    let mut text = String::new();
    for entry in walk(directory) {
        if entry.file_name().is_some_and(|name| name == "relay-pairing.json") {
            continue;
        }
        text.push_str(&std::fs::read_to_string(&entry).unwrap_or_default());
    }
    text
}

#[tokio::test(start_paused = true)]
async fn a_valid_relay_url_from_the_backend_is_dialed_as_is() {
    let harness = start(true);
    backend_replies(&harness.relay, &[r#""wss://relay.backend.example:8443""#]);
    harness.relay.wait_for_connection(1).await;
    assert_eq!(
        harness.relay.urls_dialed(),
        vec!["wss://relay.backend.example:8443".to_owned()],
        "直接連,不拼路徑,不用設定檔的網址"
    );
    assert_eq!(harness.control.status().state, RelayState::Connected);
}

#[tokio::test(start_paused = true)]
async fn an_absent_relay_url_is_not_provisioned_even_when_the_pairing_file_has_an_endpoint() {
    let harness = start(true);
    backend_replies(&harness.relay, &[""]);
    settle().await;

    let status = harness.control.status();
    assert_eq!(status.state, RelayState::Waiting);
    assert_eq!(status.last_error, Some("relay_not_provisioned"));
    assert!(harness.relay.connect_attempts().is_empty(), "不連任何網址");

    // 缺席是正常的「還沒開通」:不寫稽核,log 不含網址、金鑰、憑證。
    let text = all_text(harness.directory.path());
    assert!(!text.contains("relay url from backend ignored"), "缺席不算不合格:{text}");
    assert!(
        walk(harness.directory.path())
            .iter()
            .all(|file| !file.ends_with("audit.log") || std::fs::read_to_string(file).unwrap_or_default().is_empty()),
        "缺席不寫稽核"
    );
    for secret in ["TICKET-SECRET", KEY, "relay.example", "backend.example"] {
        assert!(!text.contains(secret), "log 與稽核不含 {secret}:{text}");
    }

    // 照一般退避重試(不是長間隔);後台之後開通就連上,不必重啟。
    backend_replies(&harness.relay, &[r#""wss://relay.backend.example""#]);
    advance(BACKOFF_MAX + Duration::from_secs(1)).await;
    harness.relay.wait_for_connection(1).await;
    assert_eq!(harness.relay.urls_dialed(), vec!["wss://relay.backend.example".to_owned()]);
    assert_eq!(harness.control.status().state, RelayState::Connected);
    assert_eq!(harness.control.status().last_error, None);
}

#[tokio::test(start_paused = true)]
async fn an_invalid_relay_url_is_treated_like_an_absent_one_and_logged_without_content() {
    let harness = start(true);
    backend_replies(
        &harness.relay,
        &[r#""wss://relay.example/path?secret=KEY-LEAK""#, "42", r#""https://relay.example""#],
    );
    settle().await;

    let status = harness.control.status();
    assert_eq!(status.state, RelayState::Waiting);
    assert_eq!(status.last_error, Some("relay_not_provisioned"));
    assert!(harness.relay.connect_attempts().is_empty());

    let text = all_text(harness.directory.path());
    assert!(text.contains("relay url from backend ignored"), "{text}");
    for secret in ["TICKET-SECRET", "KEY-LEAK", KEY, "relay.example"] {
        assert!(!text.contains(secret), "log 與稽核不含 {secret}:{text}");
    }

    advance(BACKOFF_MAX * 4).await;
    harness.relay.wait_for_connection(1).await;
    assert_eq!(harness.relay.urls_dialed(), vec!["wss://relay.example".to_owned()], "之後後台回合格網址即連上");
}

/// 真的 `WebSocketConnector` 撥號:本機 TCP 埠當「中繼服務」(wss 需要 TLS,這裡不做 TLS 伺服器,握手一定失敗;
/// 重點只在「TCP 連線撥到哪個位址」)。回 true 表示那個埠收到了連線(而且第一個位元組是 TLS ClientHello 的 0x16)。
async fn dials(listener: &tokio::net::TcpListener, ticket: &Ticket) -> bool {
    use purrdr_host_service::relay::RelayConnector;
    use purrdr_host_service::relay::real::WebSocketConnector;
    use tokio::io::AsyncReadExt;

    let connector = WebSocketConnector::with_timeout(Duration::from_secs(3));
    let attempt = connector.connect(ticket);
    let accepted = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut first = [0u8; 1];
        stream.read_exact(&mut first).await.map(|_| first[0] == 0x16).unwrap_or(false)
    };
    let (result, reached) = tokio::join!(async { tokio::time::timeout(Duration::from_secs(5), attempt).await }, async {
        tokio::time::timeout(Duration::from_millis(1500), accepted).await.unwrap_or(false)
    },);
    assert!(result.is_ok_and(|result| result.is_err()), "沒有 TLS 伺服器:握手必然失敗");
    reached
}

#[tokio::test]
async fn the_real_connector_dials_the_backends_relay_url() {
    use purrdr_host_service::relay::real::parse_reply;
    use std::time::SystemTime;

    let backend_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_url = format!("wss://127.0.0.1:{}", backend_listener.local_addr().unwrap().port());

    let with_url = parse_reply(200, &ticket_reply(&format!(r#","relayUrl":"{relay_url}""#)), SystemTime::now()).unwrap();
    assert!(dials(&backend_listener, &with_url).await, "後台給了 relayUrl:撥到 relayUrl");
}
#[test]
fn valid_relay_url_is_kept_and_missing_relay_url_is_absent_but_not_flagged() {
    use purrdr_host_service::relay::real::parse_reply;
    use std::time::SystemTime;
    let now = SystemTime::now();
    let ticket = parse_reply(200, &ticket_reply(r#","relayUrl":"wss://relay.example""#), now).unwrap();
    assert_eq!(ticket.token(), "TICKET-SECRET-u", "ticket 照舊");
    assert_eq!(ticket.relay_url(), Some("wss://relay.example"));
    assert!(!ticket.relay_url_ignored());
    let ticket = parse_reply(200, &ticket_reply(""), now).unwrap();
    assert_eq!(ticket.relay_url(), None);
    assert!(!ticket.relay_url_ignored(), "缺席不算不合格");
}

#[test]
fn invalid_relay_url_is_ignored_and_flagged() {
    use purrdr_host_service::relay::real::parse_reply;
    use std::time::SystemTime;
    let now = SystemTime::now();
    for bad in [
        r#""""#,
        r#""https://relay.example""#,
        r#""ws://relay.example""#,
        r#""wss://""#,
        r#""wss://relay.example/path""#,
        r#""wss://relay.example/""#,
        r#""wss://relay.example?x=1""#,
        r#""wss://relay.example#f""#,
        r#""wss://user:pw@relay.example""#,
        r#""wss://relay .example""#,
        r#""wss://-relay.example""#,
        r#""wss://relay-.example""#,
        r#""wss://relay.-example.com""#,
        r#""wss://relay..example""#,
        r#""wss://.relay.example""#,
        r#""wss://relay.example.""#,
        r#""wss://relay.example:0""#,
        r#""wss://relay.example:65536""#,
        r#""wss://relay.example:99999""#,
        r#""wss://relay.example:""#,
        "42",
        "null",
        r#"["wss://relay.example"]"#,
    ] {
        let ticket = parse_reply(200, &ticket_reply(&format!(r#","relayUrl":{bad}"#)), now).unwrap();
        assert_eq!(ticket.token(), "TICKET-SECRET-u", "{bad}: ticket 不受影響");
        assert_eq!(ticket.relay_url(), None, "{bad}");
        assert!(ticket.relay_url_ignored(), "{bad}");
        assert!(!format!("{ticket:?}").contains("TICKET-SECRET"));
    }
}

#[test]
fn relay_url_does_not_change_expires_at_handling() {
    use purrdr_host_service::relay::real::parse_reply;
    use std::time::SystemTime;
    let now = SystemTime::now();
    let expires = humantime::format_rfc3339_millis(now + Duration::from_secs(90)).to_string();
    let body = format!(r#"{{"ticket":"T","expiresAt":"{expires}","relayUrl":"wss://relay.example"}}"#);
    let ticket = parse_reply(200, &body, now).unwrap();
    assert!(ticket.lifetime() > Duration::from_secs(89) && ticket.lifetime() <= Duration::from_secs(90));
    assert_eq!(
        parse_reply(200, r#"{"relayUrl":"wss://relay.example"}"#, now).unwrap_err(),
        TicketError::Unavailable(Some(200))
    );
}

fn script_reply(relay: &FakeRelay, extra: &str) {
    use purrdr_host_service::relay::real::parse_reply;
    let reply = ticket_reply(&format!(r#","relayUrl":"wss://relay.backend.example"{extra}"#));
    relay.script_ticket(Ok(parse_reply(200, &reply, std::time::SystemTime::now()).unwrap()));
}

#[test]
fn update_required_in_the_backend_reply_is_parsed_and_absent_means_current() {
    use purrdr_host_service::relay::real::parse_reply;
    let now = std::time::SystemTime::now();
    let flagged = parse_reply(200, &ticket_reply(r#","updateRequired":true,"minRelayVersion":"1.2.0""#), now).unwrap();
    assert_eq!(flagged.update_notice().map(|notice| notice.min_relay_version.as_str()), Some("1.2.0"));

    let legacy = parse_reply(200, &ticket_reply(""), now).unwrap();
    assert_eq!(legacy.update_notice(), None);

    let explicit_false = parse_reply(200, &ticket_reply(r#","updateRequired":false"#), now).unwrap();
    assert_eq!(explicit_false.update_notice(), None);

    let wrong_type = parse_reply(200, &ticket_reply(r#","updateRequired":"yes","minRelayVersion":7"#), now).unwrap();
    assert_eq!(wrong_type.update_notice(), None);
}

#[test]
fn update_notice_needs_a_usable_min_relay_version() {
    use purrdr_host_service::relay::real::parse_reply;
    let now = std::time::SystemTime::now();
    let no_version = parse_reply(200, &ticket_reply(r#","updateRequired":true"#), now).unwrap();
    assert_eq!(no_version.update_notice(), None);

    let longest = "9".repeat(64);
    let at_limit = parse_reply(200, &ticket_reply(&format!(r#","updateRequired":true,"minRelayVersion":"{longest}""#)), now).unwrap();
    assert_eq!(at_limit.update_notice().map(|notice| notice.min_relay_version.clone()), Some(longest));

    let too_long = "9".repeat(65);
    let over_limit = parse_reply(200, &ticket_reply(&format!(r#","updateRequired":true,"minRelayVersion":"{too_long}""#)), now).unwrap();
    assert_eq!(over_limit.update_notice(), None);
}

#[tokio::test(start_paused = true)]
async fn status_reports_update_required_once_the_backend_flags_it() {
    let harness = start(true);
    script_reply(&harness.relay, r#","updateRequired":true,"minRelayVersion":"1.2.0""#);
    harness.relay.wait_for_connection(1).await;

    let status = harness.control.status();
    assert_eq!(status.state, RelayState::Connected, "憑證照發,連線不受影響");
    assert_eq!(status.update.map(|notice| notice.min_relay_version), Some("1.2.0".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn relay_not_bound_after_a_flagged_ticket_clears_the_update_notice() {
    use purrdr_host_service::relay::real::parse_reply;
    let harness = start(true);
    script_reply(&harness.relay, r#","updateRequired":true,"minRelayVersion":"1.2.0""#);
    let connection = harness.relay.wait_for_connection(1).await;
    assert!(harness.control.status().update.is_some());

    let body = r#"{"error":{"code":"relay_not_bound","message":"x"}}"#;
    harness
        .relay
        .script_ticket(Err(parse_reply(409, body, std::time::SystemTime::now()).unwrap_err()));
    connection.close(None).await;
    advance_until(Duration::from_secs(60), || harness.control.status().last_error == Some("relay_not_provisioned")).await;

    let status = harness.control.status();
    assert_eq!(status.last_error, Some("relay_not_provisioned"));
    assert_eq!(status.update, None, "解綁後只剩還沒開通,不留需要更新");
}

#[tokio::test(start_paused = true)]
async fn removing_the_pairing_clears_the_update_notice() {
    let harness = start(true);
    script_reply(&harness.relay, r#","updateRequired":true,"minRelayVersion":"1.2.0""#);
    harness.relay.wait_for_connection(1).await;
    assert!(harness.control.status().update.is_some());

    harness.control.store().remove().unwrap();
    harness.control.pairing_changed();
    advance_until(Duration::from_secs(60), || harness.control.status().state == RelayState::NotConfigured).await;

    assert_eq!(harness.control.status().update, None);
}

#[tokio::test(start_paused = true)]
async fn status_without_the_flag_is_unchanged() {
    let harness = start(true);
    script_reply(&harness.relay, "");
    harness.relay.wait_for_connection(1).await;

    let status = harness.control.status();
    assert_eq!(status.update, None);
}

#[test]
fn relay_not_bound_from_the_backend_means_not_provisioned() {
    use purrdr_host_service::relay::real::parse_reply;
    let body = r#"{"error":{"code":"relay_not_bound","message":"x"}}"#;
    let error = parse_reply(409, body, std::time::SystemTime::now()).unwrap_err();
    assert_eq!(error.code(), "relay_not_provisioned");
    assert!(!error.is_lasting(), "照一般退避重試,不用長間隔");
}

#[tokio::test(start_paused = true)]
async fn relay_not_bound_is_reported_like_a_missing_relay_url_and_retried() {
    use purrdr_host_service::relay::real::parse_reply;
    let harness = start(true);
    let body = r#"{"error":{"code":"relay_not_bound","message":"x"}}"#;
    harness
        .relay
        .script_ticket(Err(parse_reply(409, body, std::time::SystemTime::now()).unwrap_err()));
    settle().await;

    let status = harness.control.status();
    assert_eq!(status.state, RelayState::Waiting);
    assert_eq!(status.last_error, Some("relay_not_provisioned"));
    assert!(harness.relay.connect_attempts().is_empty());

    script_reply(&harness.relay, "");
    harness.relay.wait_for_connection(1).await;
    assert_eq!(harness.control.status().state, RelayState::Connected, "綁定後自動連上");
}

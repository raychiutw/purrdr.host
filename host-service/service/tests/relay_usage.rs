//! 中繼用量(raychiutw/purrdr.host#333):主機依 UTC 日期記下經中繼收到與送出的訊息數,跨重啟保留、只留最近幾天。
//! 計數的意義:收到 = 中繼轉來的 app 資料框;送出 = 主機送出的資料框與文字控制訊息(協定 ping／pong、中繼的通知不算)。

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::herdr_socket::{Platform, SocketEnvironment};
use purrdr_host_service::management;
use purrdr_host_service::relay::session::{self, Accept};
use purrdr_host_service::relay::usage::{Clock, DayUsage};
use purrdr_host_service::relay::{Pairing, PairingStore, RelayControl, RelayKey};
use purrdr_host_service::service_log::ServiceLog;
use purrdr_host_service::transport::{Channel, InboundFrame, OutboundFrame};
use support::fake_relay::{FakeRelay, settle};

const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";
const APP: [u8; 16] = [0xa; 16];

/// 2026-12-13 23:59:50 UTC。
const BEFORE_MIDNIGHT: u64 = 1_797_206_390;

fn pairing() -> Pairing {
    Pairing {
        key: RelayKey::parse(KEY).unwrap(),
        relay_url: "https://relay.example".to_owned(),
    }
}

fn echo_accept() -> Accept {
    Arc::new(|mut channel: Channel, _token: Option<String>| {
        Box::pin(async move {
            while let Some(frame) = channel.incoming.next().await {
                if let InboundFrame::Text(text) = frame {
                    let _ = channel.outgoing.send(OutboundFrame::Text(format!("echo:{text}"))).await;
                }
            }
        })
    })
}

/// 測試手動撥的 UTC 時鐘。
#[derive(Clone)]
struct TestClock(Arc<Mutex<u64>>);

impl TestClock {
    fn at(unix_seconds: u64) -> Self {
        TestClock(Arc::new(Mutex::new(unix_seconds)))
    }

    fn set(&self, unix_seconds: u64) {
        *self.0.lock().unwrap() = unix_seconds;
    }

    fn clock(&self) -> Clock {
        let seconds = self.0.clone();
        Arc::new(move || UNIX_EPOCH + Duration::from_secs(*seconds.lock().unwrap()))
    }
}

struct Harness {
    relay: FakeRelay,
    control: RelayControl,
    _task: tokio::task::JoinHandle<()>,
}

fn start(directory: &std::path::Path, clock: &TestClock) -> Harness {
    PairingStore::new(directory).save(&pairing()).unwrap();
    let relay = FakeRelay::new();
    let control = RelayControl::with_clock(directory, true, clock.clock());
    let task = control.spawn(relay.backend(), session::passthrough(), echo_accept(), ServiceLog::under(directory));
    Harness { relay, control, _task: task }
}

async fn app_says(connection: &support::fake_relay::FakeConnection, text: &str) {
    connection.app_sends(APP, text.as_bytes()).await;
    settle().await;
}

fn usage_file(directory: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(directory.join("relay-usage.json")).expect("用量檔")).unwrap()
}

#[tokio::test(start_paused = true)]
async fn messages_in_and_out_are_counted_and_pings_and_notices_are_not() {
    let directory = tempfile::tempdir().unwrap();
    let clock = TestClock::at(BEFORE_MIDNIGHT);
    let harness = start(directory.path(), &clock);
    let connection = harness.relay.wait_for_connection(1).await;
    settle().await;
    // 連上後只送出一則 app 金鑰清單;連線通知與協定 ping 都不算。
    connection.app_up(APP).await;
    settle().await;
    assert_eq!(harness.control.status().usage, DayUsage { received: 0, sent: 1 });
    assert_eq!(harness.control.status().usage_date, "2026-12-13");

    app_says(&connection, "token").await;
    app_says(&connection, "hello").await;
    app_says(&connection, "again").await;
    // 收 3 則;送出:金鑰清單 1 + 兩則 echo(第一則是權杖,不回)。
    assert_eq!(harness.control.status().usage, DayUsage { received: 3, sent: 3 });
}

#[tokio::test(start_paused = true)]
async fn the_count_starts_again_at_the_utc_date_change_and_keeps_the_days_before() {
    let directory = tempfile::tempdir().unwrap();
    let clock = TestClock::at(BEFORE_MIDNIGHT);
    let harness = start(directory.path(), &clock);
    let connection = harness.relay.wait_for_connection(1).await;
    connection.app_up(APP).await;
    app_says(&connection, "token").await;
    app_says(&connection, "one").await;
    assert_eq!(harness.control.status().usage, DayUsage { received: 2, sent: 2 });

    clock.set(BEFORE_MIDNIGHT + 10);
    assert_eq!(harness.control.status().usage_date, "2026-12-14");
    assert_eq!(harness.control.status().usage, DayUsage::default(), "換日後今天從 0 開始");
    app_says(&connection, "two").await;
    assert_eq!(harness.control.status().usage, DayUsage { received: 1, sent: 1 });

    PairingStore::new(directory.path()).remove().unwrap();
    harness.control.pairing_changed();
    settle().await;
    let file = usage_file(directory.path());
    assert_eq!(file["days"]["2026-12-13"], serde_json::json!({"received": 2, "sent": 2}));
    assert_eq!(file["days"]["2026-12-14"]["received"], 1);
}

#[tokio::test(start_paused = true)]
async fn the_numbers_survive_a_restart_and_the_file_has_no_key_or_content() {
    let directory = tempfile::tempdir().unwrap();
    let clock = TestClock::at(BEFORE_MIDNIGHT);
    {
        let harness = start(directory.path(), &clock);
        let connection = harness.relay.wait_for_connection(1).await;
        connection.app_up(APP).await;
        app_says(&connection, "token").await;
        app_says(&connection, "secret-content").await;
        PairingStore::new(directory.path()).remove().unwrap();
        harness.control.pairing_changed();
        settle().await;
    }
    let restarted = RelayControl::with_clock(directory.path(), true, clock.clone().clock());
    // 送出含移除配對時送的空金鑰清單。
    assert_eq!(restarted.status().usage, DayUsage { received: 2, sent: 3 });
    let text = std::fs::read_to_string(directory.path().join("relay-usage.json")).unwrap();
    assert!(
        !text.contains(KEY) && !text.contains("secret-content") && !text.contains("relay.example"),
        "{text}"
    );
}

#[tokio::test(start_paused = true)]
async fn only_the_most_recent_seven_days_are_kept() {
    let directory = tempfile::tempdir().unwrap();
    let mut days = serde_json::Map::new();
    for day in 1..=10 {
        days.insert(format!("2026-12-{day:02}"), serde_json::json!({"received": day, "sent": day}));
    }
    std::fs::write(directory.path().join("relay-usage.json"), serde_json::json!({ "days": days }).to_string()).unwrap();
    let clock = TestClock::at(BEFORE_MIDNIGHT);
    let harness = start(directory.path(), &clock);
    let connection = harness.relay.wait_for_connection(1).await;
    connection.app_up(APP).await;
    app_says(&connection, "token").await;
    PairingStore::new(directory.path()).remove().unwrap();
    harness.control.pairing_changed();
    settle().await;
    let kept: Vec<String> = usage_file(directory.path())["days"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(kept.len(), 7, "{kept:?}");
    assert!(kept.contains(&"2026-12-13".to_owned()) && !kept.contains(&"2026-12-03".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_damaged_usage_file_is_treated_as_empty() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("relay-usage.json"), "not json").unwrap();
    let control = RelayControl::with_clock(directory.path(), true, TestClock::at(BEFORE_MIDNIGHT).clock());
    assert_eq!(control.status().usage, DayUsage::default());
}

fn cli_status(directory: &std::path::Path, now: SystemTime) -> String {
    let arguments = vec![
        "relay".to_owned(),
        "status".to_owned(),
        "--state-dir".to_owned(),
        directory.to_string_lossy().into_owned(),
    ];
    management::run_with_input(
        &arguments,
        Platform::current(),
        &SocketEnvironment::default(),
        now,
        &mut std::io::Cursor::new(Vec::new()),
    )
    .unwrap()
}

#[test]
fn the_cli_status_shows_todays_usage_without_the_key() {
    let directory = tempfile::tempdir().unwrap();
    PairingStore::new(directory.path()).save(&pairing()).unwrap();
    std::fs::write(
        directory.path().join("relay-usage.json"),
        r#"{"days":{"2026-12-13":{"received":12,"sent":8},"2026-12-12":{"received":99,"sent":99}}}"#,
    )
    .unwrap();
    let output = cli_status(directory.path(), UNIX_EPOCH + Duration::from_secs(BEFORE_MIDNIGHT));
    assert!(
        output.contains("2026-12-13") && output.contains("12 received") && output.contains("8 sent"),
        "{output}"
    );
    assert!(!output.contains(KEY) && !output.contains("99"), "{output}");

    let next_day = cli_status(directory.path(), UNIX_EPOCH + Duration::from_secs(BEFORE_MIDNIGHT + 10));
    assert!(
        next_day.contains("2026-12-14") && next_day.contains("0 received") && next_day.contains("0 sent"),
        "{next_day}"
    );
}

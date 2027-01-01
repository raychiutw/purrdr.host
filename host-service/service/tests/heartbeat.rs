//! 心跳(#58):主機服務定期送 WebSocket ping;app 一段時間沒有任何回應(含 pong)就斷線，app 重連後對帳。
//!
//! 三條都用暫停的 tokio 時鐘(`start_paused`):主機服務的計時全走 `tokio::time`,執行緒閒置時時間自動快轉,
//! 所以結果只取決於「經過多少虛擬時間」,不受機器負載影響(#354)。
//! 連線走記憶體(`connect_websocket_in_memory`),`hello` 問 herdr 時時間不走(`without_time_passing`):虛擬時間不會在真的 I/O 送達前先走掉。

use crate::support;

use std::time::Duration;

use purrdr_host_service::Heartbeat;
use serde_json::json;
use support::{FakeHerdr, TestClient, recorded, start_service_with_heartbeat, without_time_passing};
use tokio_tungstenite::tungstenite::Message;

const SHORT: Heartbeat = Heartbeat {
    interval: Duration::from_millis(50),
    timeout: Duration::from_millis(300),
};

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await
}

#[tokio::test(start_paused = true)]
async fn host_service_pings_the_app_and_a_responsive_app_stays_connected() {
    let herdr = herdr().await;
    let service = start_service_with_heartbeat(herdr.socket.clone(), SHORT).await;
    let mut client = TestClient::connect_websocket_in_memory(&service).await;

    let (frames, ended) = client.read_for(Duration::from_millis(900)).await;
    let agents = without_time_passing(client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1}))).await;

    assert!(!ended, "有回 pong 的 app 不會被斷線");
    assert!(frames.iter().filter(|frame| matches!(frame, Message::Ping(_))).count() >= 3, "{frames:?}");
    assert_eq!(agents["type"], "welcome");
}

#[tokio::test(start_paused = true)]
async fn an_app_that_stops_answering_is_disconnected_after_the_timeout() {
    let herdr = herdr().await;
    let service = start_service_with_heartbeat(herdr.socket.clone(), SHORT).await;
    let mut client = TestClient::connect_websocket_in_memory(&service).await;

    // 不讀就不會回 pong(網路斷了、app 被凍結):虛擬時間過了逾時(300 ms)，連線就該被關掉。
    tokio::time::sleep(Duration::from_millis(900)).await;
    let (_, ended) = client.read_for(Duration::from_secs(2)).await;

    assert!(ended, "逾時沒有回應的連線被主機服務關閉");
}

#[tokio::test(start_paused = true)]
async fn an_app_that_stops_answering_after_talking_is_disconnected_after_the_timeout() {
    let herdr = herdr().await;
    let service = start_service_with_heartbeat(herdr.socket.clone(), SHORT).await;
    let mut client = TestClient::connect_websocket_in_memory(&service).await;
    without_time_passing(client.request(json!({"type": "hello", "request_id": "r1", "protocol_version": 1}))).await;

    // 計時從最後一次收到 frame 起算，不因主機服務自己的定期工作(例如重新驗證權杖)重設。
    tokio::time::sleep(Duration::from_millis(900)).await;
    let (_, ended) = client.read_for(Duration::from_secs(2)).await;

    assert!(ended, "講過話後才停止回應的連線也會被關閉");
}

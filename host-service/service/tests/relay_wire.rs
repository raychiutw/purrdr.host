//! 正式的 WebSocket 連線器(raychiutw/purrdr.host#219)對本機的 WebSocket 伺服器:Bearer 憑證、文字通知、二進位資料、協定 ping／pong、被拒的狀態碼。

// tungstenite 的握手 callback 簽名固定回大的 ErrorResponse，不是我們能改的。
#![allow(clippy::result_large_err)]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::relay::real::WebSocketConnector;
use purrdr_host_service::relay::{ConnectError, Pairing, RelayConnector, RelayKey, Ticket, WireIn, WireOut};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;

/// 憑證附上後台下發的中繼網址(連線器只連這個網址)。
fn ticket(port: u16, token: &str) -> Ticket {
    Ticket::new(token, Duration::from_secs(120)).with_relay_url(format!("ws://127.0.0.1:{port}"))
}

fn pairing(port: u16) -> Pairing {
    // 連線器本身不限 wss(格式檢查在 `validate`);測試連本機的 ws://。
    Pairing {
        key: RelayKey::parse(&"0".repeat(64)).unwrap(),
        ticket_endpoint: "https://backend.example/t".to_owned(),
        relay_endpoint: format!("ws://127.0.0.1:{port}"),
    }
}

#[tokio::test]
async fn connects_with_a_bearer_ticket_and_exchanges_frames() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen = None;
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
            seen = request.headers().get("authorization").map(|value| value.to_str().unwrap().to_owned());
            Ok(response)
        })
        .await
        .unwrap();
        socket.send(Message::text(r#"{"type":"app","state":"up","id":"00"}"#)).await.unwrap();
        // 收主機的資料與 ping(tungstenite 讀到 ping 會自動回 pong)。
        let mut binary = None;
        while binary.is_none() {
            if let Message::Binary(bytes) = socket.next().await.unwrap().unwrap() {
                binary = Some(bytes.to_vec());
            }
        }
        socket.send(Message::binary(vec![1, 2, 3])).await.unwrap();
        socket.close(None).await.ok();
        (seen, binary.unwrap())
    });

    let mut link = WebSocketConnector::default().connect(&pairing(port), &ticket(port, "T-123")).await.unwrap();
    assert!(matches!(link.incoming.recv().await, Some(WireIn::Text(text)) if text.contains("\"up\"")));
    link.outgoing.send(WireOut::Ping).await.unwrap();
    link.outgoing.send(WireOut::Binary(vec![9, 8, 7])).await.unwrap();
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), link.incoming.recv()).await.unwrap() {
        events.push(event);
    }
    assert!(events.contains(&WireIn::Pong), "ping 要收到 pong:{events:?}");
    assert!(events.contains(&WireIn::Binary(vec![1, 2, 3])));
    assert!(matches!(events.last(), Some(WireIn::Close(_))), "{events:?}");
    let (authorization, binary) = server.await.unwrap();
    assert_eq!(authorization.as_deref(), Some("Bearer T-123"));
    assert_eq!(binary, vec![9, 8, 7]);
}

#[tokio::test]
async fn a_rejected_upgrade_reports_the_status_code() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ = tokio_tungstenite::accept_hdr_async(stream, |_: &Request, _: Response| {
            let mut rejection = ErrorResponse::new(Some("{}".to_owned()));
            *rejection.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            Err(rejection)
        })
        .await;
    });

    let error = WebSocketConnector::default()
        .connect(&pairing(port), &ticket(port, "T"))
        .await
        .err()
        .expect("被拒絕");
    assert_eq!(error, ConnectError::Rejected(429));
    assert_eq!(error.code(), "relay_quota_exhausted");
}

#[tokio::test]
async fn an_unreachable_relay_is_a_network_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = WebSocketConnector::default()
        .connect(&pairing(port), &ticket(port, "T"))
        .await
        .err()
        .expect("連不上");
    assert_eq!(error, ConnectError::Network);
}

#[tokio::test]
async fn a_relay_that_never_answers_the_upgrade_times_out_as_a_network_error() {
    // 接受 TCP 但永遠不回 HTTP upgrade(黑洞或半開的端點)。
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let _silent = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let connector = WebSocketConnector::with_timeout(Duration::from_millis(300));
    let outcome = tokio::time::timeout(Duration::from_secs(5), connector.connect(&pairing(port), &ticket(port, "T")))
        .await
        .expect("連線器自己要有逾時,不能一直卡著");
    assert_eq!(outcome.err().expect("逾時"), ConnectError::Network);
}

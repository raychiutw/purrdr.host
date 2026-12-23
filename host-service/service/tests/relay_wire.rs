//! 正式的 WebSocket 連線器(raychiutw/purrdr.host#219、#331)對本機的 WebSocket 伺服器:`/v1/host` 路徑與主機中繼金鑰 header、文字通知、二進位資料、協定 ping／pong、被拒的狀態碼。

// tungstenite 的握手 callback 簽名固定回大的 ErrorResponse，不是我們能改的。
#![allow(clippy::result_large_err)]

use crate::support::HANG_LIMIT;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use purrdr_host_service::relay::real::WebSocketConnector;
use purrdr_host_service::relay::{ConnectError, Pairing, RelayConnector, RelayKey, WireIn, WireOut};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;

const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

/// 指到本機假伺服器的配對(`http://` 只給測試:設定檔驗證只收 https,連線器把它當 `ws://`)。
fn pairing(port: u16) -> Pairing {
    Pairing {
        key: RelayKey::parse(KEY).unwrap(),
        relay_url: format!("http://127.0.0.1:{port}"),
    }
}

#[tokio::test]
async fn connects_to_the_host_path_with_the_key_header_and_exchanges_frames() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen = None;
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
            seen = Some((
                request.uri().path().to_owned(),
                request.headers().get("purrdr-relay-key").map(|value| value.to_str().unwrap().to_owned()),
                request.headers().contains_key("authorization"),
            ));
            Ok(response)
        })
        .await
        .unwrap();
        socket.send(Message::text(r#"{"type":"app","state":"up","id":"00"}"#)).await.unwrap();
        // 收主機的資料與 ping(tungstenite 讀到 ping 會自動回 pong)。
        let (mut binary, mut text) = (None, None);
        while binary.is_none() || text.is_none() {
            match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => binary = Some(bytes.to_vec()),
                Message::Text(control) => text = Some(control.to_string()),
                _ => {}
            }
        }
        socket.send(Message::binary(vec![1, 2, 3])).await.unwrap();
        socket.close(None).await.ok();
        (seen, binary.unwrap(), text.unwrap())
    });

    let mut link = WebSocketConnector::default().connect(&pairing(port)).await.unwrap();
    assert!(matches!(link.incoming.recv().await, Some(WireIn::Text(text)) if text.contains("\"up\"")));
    link.outgoing.send(WireOut::Ping).await.unwrap();
    link.outgoing
        .send(WireOut::Text(r#"{"type":"app_keys","v":1,"keys":[]}"#.to_owned()))
        .await
        .unwrap();
    link.outgoing.send(WireOut::Binary(vec![9, 8, 7])).await.unwrap();
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(HANG_LIMIT, link.incoming.recv()).await.unwrap() {
        events.push(event);
    }
    assert!(events.contains(&WireIn::Pong), "ping 要收到 pong:{events:?}");
    assert!(events.contains(&WireIn::Binary(vec![1, 2, 3])));
    assert!(matches!(events.last(), Some(WireIn::Close(_))), "{events:?}");
    let (seen, binary, text) = server.await.unwrap();
    assert_eq!(
        seen,
        Some(("/v1/host".to_owned(), Some(KEY.to_owned()), false)),
        "金鑰只放 Purrdr-Relay-Key,不放網址或 Authorization"
    );
    assert_eq!(binary, vec![9, 8, 7]);
    assert_eq!(text, r#"{"type":"app_keys","v":1,"keys":[]}"#);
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

    let error = WebSocketConnector::default().connect(&pairing(port)).await.err().expect("被拒絕");
    assert_eq!(error, ConnectError::Rejected(429));
    assert_eq!(error.code(), "relay_quota_exhausted");
}

#[tokio::test]
async fn an_unreachable_relay_is_a_network_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = WebSocketConnector::default().connect(&pairing(port)).await.err().expect("連不上");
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
    let outcome = tokio::time::timeout(HANG_LIMIT, connector.connect(&pairing(port)))
        .await
        .expect("連線器自己要有逾時,不能一直卡著");
    assert_eq!(outcome.err().expect("逾時"), ConnectError::Network);
}

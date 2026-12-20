//! `FakeHerdr::hold_next` 只卡住被 hold 的那個回覆,同一條連線上的推送照常送達(#354)。
//! 以前連線迴圈在 hold 期間整個停住,推送被擋到對方的請求逾時才放行,
//! 測試因此固定多等 10 秒(herdr 用戶端的請求逾時)。

#![cfg(unix)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use support::FakeHerdr;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[tokio::test]
async fn a_held_reply_does_not_block_pushes_on_the_same_connection() {
    let herdr = FakeHerdr::start(vec![
        ("events.subscribe", json!({"result": {"type": "subscription_started"}})),
        ("ping", json!({"result": {"type": "pong"}})),
    ])
    .await;
    let stream = UnixStream::connect(herdr.socket.path()).await.expect("連上假 herdr");
    let (reading, mut writing) = stream.into_split();
    let mut lines = BufReader::new(reading).lines();

    // 這條連線先成為訂閱。
    writing
        .write_all(b"{\"id\":\"s\",\"method\":\"events.subscribe\",\"params\":{\"subscriptions\":[{\"type\":\"pane.created\"}]}}\n")
        .await
        .unwrap();
    let started: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(started["id"], "s");

    // 同一條連線上再送一個請求並卡住它的回覆。
    let gate = herdr.hold_next("ping");
    writing.write_all(b"{\"id\":\"p\",\"method\":\"ping\",\"params\":{}}\n").await.unwrap();
    herdr.wait_until(|herdr| herdr.methods().iter().any(|method| method == "ping")).await;

    // 回覆還卡著時推一行事件:它要先送達(逾時只在被擋住的失敗情況下才會用到,當卡死保險)。
    herdr.push_event(json!({"event": "pane_created", "data": {"pane": {"pane_id": "w1:pZ"}, "workspace_id": "w1"}}));
    let first = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
        .await
        .expect("被 hold 的回覆擋住了同一條連線的推送")
        .unwrap()
        .unwrap();
    assert!(first.contains("pane_created"), "先到的是推送,不是被卡住的回覆:{first}");

    // 放行後,被卡住的回覆才送出(依序回覆沒有被打亂)。
    gate.release();
    let second: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(second["id"], "p");
}

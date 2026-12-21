//! 串流轉接的測試:用 `cat` 當 herdr,測試寫進它 stdin 的行原樣成為 stdout 的 `terminal.frame`。
//! 另開檔案是因為 `no_command_execution` 守門要求 `pane_terminal.rs` 只有一個子行程入口。
use super::*;

fn line(seq: i64, bytes: &str) -> Vec<u8> {
    let bytes = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("{{\"type\":\"terminal.frame\",\"seq\":{seq},\"width\":80,\"height\":4,\"full\":false,\"bytes\":\"{bytes}\"}}\n").into_bytes()
}

/// 用 `cat` 當 herdr:測試寫進它的 stdin 的行,原樣成為 stdout 的 `terminal.frame`。
#[tokio::test]
async fn a_diff_held_during_a_history_read_is_followed_by_a_full_frame() {
    let models = TerminalModels::default();
    models.ensure("p_1", 80, 4);
    let mut cat = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = cat.stdin.take().unwrap();
    let (outgoing, mut received) = mpsc::channel(16);
    let (_stop, stopped) = oneshot::channel();
    tokio::spawn(relay(
        cat,
        "s1".into(),
        outgoing,
        stopped,
        Duration::ZERO,
        ModelFeed::new(models.clone(), "p_1".into()),
    ));

    models.begin_history_read("p_1");
    stdin.write_all(&line(1, "\x1b[1;1Hheld")).await.unwrap();
    while models.screen_text("p_1").is_none_or(|rows| rows.first().is_none_or(|row| row != "held")) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    models.finish_history_read("p_1", 80, None);
    models.end_history_read("p_1");
    stdin.write_all(&line(2, "\x1b[2;1Hnext")).await.unwrap();

    // 被擋下的 seq 1 不外送;放行後第一則一定是完整畫面(手機沒收到 seq 1,後面的差異接不上)。
    let Some(ServerMessage::PaneTerminalFrame(frame)) = received.recv().await else {
        panic!("要收到畫面")
    };
    assert!(frame.full, "放行後第一則必須是完整畫面:{frame:?}");
    let screen = base64::engine::general_purpose::STANDARD.decode(&frame.bytes).unwrap();
    let screen = String::from_utf8_lossy(&screen);
    assert!(screen.contains("held"), "完整畫面要包含被擋下的內容:{screen:?}");
}

/// 放行後沒有新畫面進來也要補送:手機被擋下的差異不會自己補上。
#[tokio::test]
async fn a_full_frame_follows_the_end_of_a_history_read_even_when_no_frame_arrives() {
    let models = TerminalModels::default();
    models.ensure("p_1", 80, 4);
    let mut cat = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = cat.stdin.take().unwrap();
    let (outgoing, mut received) = mpsc::channel(16);
    let (_stop, stopped) = oneshot::channel();
    tokio::spawn(relay(
        cat,
        "s1".into(),
        outgoing,
        stopped,
        Duration::ZERO,
        ModelFeed::new(models.clone(), "p_1".into()),
    ));
    models.begin_history_read("p_1");
    stdin.write_all(&line(7, "\x1b[1;1Hheld")).await.unwrap();
    while models.screen_text("p_1").is_none_or(|rows| rows.first().is_none_or(|row| row != "held")) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    models.finish_history_read("p_1", 80, None);
    models.end_history_read("p_1");

    let message = tokio::time::timeout(Duration::from_secs(30), received.recv()).await.expect("要補送完整畫面");
    let Some(ServerMessage::PaneTerminalFrame(frame)) = message else {
        panic!("要收到畫面")
    };
    assert!(frame.full);
    assert_eq!(frame.seq, 7);
}

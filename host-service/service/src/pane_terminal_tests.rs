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

/// 閘門放行後,新的差異 frame 比「放行」通知先被處理:不能把差異照常送出(手機接不上),
/// 要改送包含它的完整畫面,而且 seq 單調不倒退(之後的補送不能用更舊的 seq)。
#[test]
fn a_frame_processed_right_after_the_gate_opens_goes_out_as_a_full_frame_with_a_monotonic_seq() {
    let models = TerminalModels::default();
    models.ensure("p_1", 80, 4);
    let feed = ModelFeed::new(models.clone(), "p_1".into());
    let (mut held, mut last_seq) = (false, 0);
    let frame = |seq: i64, text: &str| PaneTerminalFrame {
        stream_id: "s1".into(),
        seq,
        width: 80,
        height: 4,
        full: false,
        bytes: base64::engine::general_purpose::STANDARD.encode(text),
    };

    models.begin_history_read("p_1");
    assert!(feed.route("s1", &mut held, &mut last_seq, frame(5, "\x1b[1;1Hheld")).is_none());
    models.finish_history_read("p_1", 80, None);
    models.end_history_read("p_1");
    // 放行通知還沒輪到處理,seq 6 的差異先到。
    let sent = feed.route("s1", &mut held, &mut last_seq, frame(6, "\x1b[2;1Hnext")).expect("要送出");

    assert!(sent.full, "要送完整畫面,不是手機接不上的差異");
    assert_eq!(sent.seq, 6, "seq 不能倒退到被擋下那則的 5");
    let screen = String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(&sent.bytes).unwrap()).into_owned();
    assert!(screen.contains("held") && screen.contains("next"), "完整畫面要含被擋下與新的內容:{screen:?}");
    assert!(!held, "補送過就不再補");
    // 之後的畫面照常是差異。
    assert!(!feed.route("s1", &mut held, &mut last_seq, frame(7, "\x1b[3;1Hmore")).unwrap().full);
}

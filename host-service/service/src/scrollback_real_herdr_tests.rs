//! 對真的 herdr 的實測(預設不跑,見 `real_herdr_full_scrollback`)。另開檔案是因為 `no_command_execution` 守門
//! 只允許列出的檔案出現子行程。
use std::sync::Arc;
use std::time::Duration;

use super::tests::text_lines;
use super::*;
use crate::terminal_model::TerminalModels;

/// 真的 herdr 實測(預設不跑):`PURRDR_REAL_HERDR_SESSION=<測試用 session> PURRDR_REAL_HERDR_PANE=<pane id>` 指向
/// 一個已經印過 `seq 1 N | sed s/^/L/` 的 Pane(自己開的測試 session,不要指到使用者的)。
/// `cargo test -p purrdr-host-service --lib real_herdr -- --ignored --nocapture`
#[tokio::test]
#[ignore = "需要真的 herdr 測試 session"]
async fn real_herdr_full_scrollback() {
    use crate::herdr_socket::{HerdrSocket, Platform, SocketEnvironment};

    let session = std::env::var("PURRDR_REAL_HERDR_SESSION").expect("PURRDR_REAL_HERDR_SESSION");
    let pane = std::env::var("PURRDR_REAL_HERDR_PANE").expect("PURRDR_REAL_HERDR_PANE");
    let socket = HerdrSocket::resolve(Platform::Unix, Some(&session), &SocketEnvironment::from_process()).unwrap();
    let client = Arc::new(HerdrClient::new(socket));
    let before = client.scroll_info(&pane).await.unwrap();
    println!("herdr scrollback:{before:?}");

    let models = TerminalModels::default();
    models.ensure(&pane, 80, before.viewport_rows);
    let mut observer = tokio::process::Command::new("herdr")
        .args(["--session", &session, "terminal", "session", "observe", &pane, "--cols", "80", "--rows"])
        .arg(before.viewport_rows.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdout = tokio::io::BufReader::new(observer.stdout.take().unwrap());
    let feeding = {
        let (models, pane) = (models.clone(), pane.clone());
        tokio::spawn(async move { crate::resident_models::relay(stdout, &models, &pane).await })
    };
    while models.screen_text(&pane).is_none_or(|rows| rows.is_empty()) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let outcome = ensure_history(client.clone(), &models, &pane).await;

    let after = client.scroll_info(&pane).await.unwrap();
    let replay = models.replay(&pane).unwrap();
    let lines = text_lines(&replay.bytes);
    println!(
        "outcome:{outcome:?} 重播歷史:{} 行 捲動位置:{} -> {}",
        replay.summary.history_lines, before.offset, after.offset
    );
    assert_eq!(after.offset, before.offset, "捲動位置要還原");
    // 讀取期間 Pane 還在輸出時 scrollback 會變長(已滿時則最舊的列被擠掉),所以只要求不少於開始時、不多於結束時。
    assert!(replay.summary.history_lines >= before.max.min(10_000), "歷史比開始時還短");
    assert!(
        replay.summary.history_lines <= after.max.max(before.max) + 40,
        "歷史比 herdr 的 scrollback 還長"
    );
    let numbers: Vec<usize> = lines.iter().filter_map(|line| line.strip_prefix('L')?.parse().ok()).collect();
    let breaks: Vec<(usize, usize, usize)> = numbers
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[1] != pair[0] + 1)
        .map(|(index, pair)| (index, pair[0], pair[1]))
        .collect();
    println!("編號不連續處(位置,前,後):{:?}", &breaks[..breaks.len().min(10)]);
    // Pane 在輸出時,歷史與畫面的接縫處可能缺幾列(最後一次補讀之後、model 畫面定下來之前捲出去的);
    // 測試資料 `seq` 結束後接著另一段編號,那一處本來就不連續。其餘位置一律要連續。
    let seam = replay.summary.history_lines.saturating_sub(1);
    let unexpected: Vec<_> = breaks
        .iter()
        .filter(|(index, before, after)| !(*before == 130_000 && *after < 100_000) && !(*index + 1 >= seam && *index <= seam && after - before < 64))
        .collect();
    assert!(unexpected.is_empty(), "編號要連續(接縫處最多缺幾列):{unexpected:?}");
    println!("第一行 L{} 最後一行 L{} 共 {} 行編號", numbers[0], numbers[numbers.len() - 1], numbers.len());
    feeding.abort();
}

//! Pane 終端機重播(#202):主機服務以 headless terminal model 吃 herdr 的畫面更新，app 重連後以
//! `pane.terminal.replay` 取回歷史、畫面、游標與輸入模式。以真正的 WebSocket client 從協定這一端驗證。
//!
//! 假的 herdr CLI 是這支測試執行檔本身(`fake-herdr` 參數)，依 target 名稱產生畫面更新，所以不用 libtest(`harness = false`)。
//! 畫面更新與真的 herdr 一樣是「整個 viewport 以游標定位重畫」,不含任何換行(fixtures/herdr-0.9.5/session-control)。
//!
//! target 的格式:
//! - `scroll-<總行數>-<每個畫面更新捲幾行>[-exit]`:輸出第 1..N 行(每行 80 字元，第 n 行以 `row nnnnn ` 開頭)，
//!   viewport 12 行；帶 `-exit` 時最後送「terminal … exited」,否則等到 stdin EOF 才送 detached。
//! - `modes`:一個完整畫面，開了滑鼠 click、SGR 編碼、bracketed paste，游標停在第 5 列第 7 欄並隱藏。

mod support;

use std::future::Future;
use std::io::{Read, Write};
use std::pin::Pin;
use std::time::Duration;

use base64::Engine;
use purrdr_host_service::herdr_cli::HerdrCli;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_herdr_cli};

const FAKE_HERDR: &str = "fake-herdr";
const WIDTH: usize = 80;
const HEIGHT: usize = 12;
const HISTORY_LIMIT: usize = 10_000;
const CHUNK_BYTES: usize = 64 * 1024;

// MARK: - 假的 herdr CLI

fn line_text(number: usize) -> String {
    let mut text = format!("row {number:05} ");
    while text.len() < WIDTH - 1 {
        text.push('x');
    }
    text
}

fn frame_line(sequence: usize, full: bool, bytes: &[u8]) -> String {
    json!({
        "type": "terminal.frame", "seq": sequence, "width": WIDTH, "height": HEIGHT, "full": full, "encoding": "ansi",
        "bytes": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
    .to_string()
}

/// viewport 顯示第 `last - 11` 到 `last` 行:每列游標定位後重畫整行。
fn viewport(last: usize, clear_first: bool) -> Vec<u8> {
    let mut bytes = b"\x1b[?2026h\x1b[?25l".to_vec();
    if clear_first {
        bytes.extend_from_slice(b"\x1b[2J");
    }
    for row in 0..HEIGHT {
        let number = last + 1 + row - HEIGHT;
        bytes.extend_from_slice(format!("\x1b[{};1H{}\x1b[K", row + 1, line_text(number)).as_bytes());
    }
    bytes.extend_from_slice(format!("\x1b[{};1H\x1b[?25h\x1b[?2026l", HEIGHT).as_bytes());
    bytes
}

fn scenario_lines(target: &str) -> Vec<String> {
    if target == "modes" {
        let bytes = b"\x1b[?2026h\x1b[2J\x1b[1;1Hhello\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[5;7H\x1b[?25l\x1b[?2026l".to_vec();
        return vec![frame_line(1, true, &bytes)];
    }
    let parts: Vec<&str> = target.split('-').collect();
    let total: usize = parts[1].parse().unwrap();
    let step: usize = parts[2].parse().unwrap();
    let mut lines = vec![frame_line(1, true, &viewport(HEIGHT, true))];
    let mut last = HEIGHT;
    while last < total {
        last = (last + step).min(total);
        lines.push(frame_line(lines.len() + 1, false, &viewport(last, false)));
    }
    lines
}

/// `fake-herdr <紀錄檔> terminal session control|observe <target> --cols N --rows N`
fn fake_herdr(arguments: &[String]) -> i32 {
    let herdr_arguments = &arguments[1..];
    let subcommand = herdr_arguments.iter().position(|argument| argument == "terminal").unwrap();
    let observe = herdr_arguments[subcommand + 2] == "observe";
    let target = herdr_arguments[subcommand + 3].as_str();
    let mut stdout = std::io::stdout();
    let mut print = |line: &str| {
        writeln!(stdout, "{line}").unwrap();
        stdout.flush().unwrap();
    };
    scenario_lines(target).iter().for_each(|line| print(line));
    if target.ends_with("-exit") {
        print(&json!({"type": "terminal.closed", "reason": format!("terminal {target} exited")}).to_string());
        return 0;
    }
    if observe {
        loop {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // control:讀到 stdin 關閉(app 關閉串流)才結束。
    let mut sink = Vec::new();
    let _ = std::io::stdin().lock().read_to_end(&mut sink);
    print(&json!({"type": "terminal.closed", "reason": "detached"}).to_string());
    0
}

// MARK: - 測試環境

struct Harness {
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Harness {
    async fn start() -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let herdr_cli = HerdrCli::at_path(std::env::current_exe().unwrap(), vec![FAKE_HERDR.to_owned(), "unused.log".to_owned()]);
        let service = start_service_with_herdr_cli(herdr.socket.clone(), herdr_cli).await;
        Harness { _herdr: herdr, service }
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client.request(hello()).await;
        client
    }

    async fn read_only_client(&self) -> TestClient {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client.request(hello()).await;
        client
    }
}

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1})
}

fn open(request_id: &str, target: &str) -> Value {
    json!({"type": "pane.terminal.open", "request_id": request_id, "target": target, "columns": WIDTH, "rows": HEIGHT})
}

fn replay_request(request_id: &str, target: &str) -> Value {
    json!({"type": "pane.terminal.replay", "request_id": request_id, "target": target})
}

/// 開串流並收完它的畫面更新(帶 `-exit` 時一直收到 closed)，這之後 model 已吃完所有畫面。
async fn open_and_drain(client: &mut TestClient, request_id: &str, target: &str) {
    client.request(open(request_id, target)).await;
    let expected_frames = scenario_lines(target).len();
    let mut frames = 0;
    while frames < expected_frames {
        let message = client.receive().await;
        assert_eq!(message["type"], "pane.terminal.frame", "{message}");
        frames += 1;
    }
    if target.ends_with("-exit") {
        let closed = client.receive().await;
        assert_eq!(closed["type"], "pane.terminal.closed");
    }
}

/// 一次重播:`(chunk 訊息, 結束標記)`。
struct Replay {
    chunks: Vec<Value>,
    end: Value,
}

impl Replay {
    fn bytes(&self) -> Vec<u8> {
        self.chunks
            .iter()
            .flat_map(|chunk| base64::engine::general_purpose::STANDARD.decode(chunk["bytes"].as_str().unwrap()).unwrap())
            .collect()
    }

    /// 去掉跳脫序列後的文字行(略過空行)。
    fn text_lines(&self) -> Vec<String> {
        strip_escapes(&self.bytes())
            .replace("\r\n", "\n")
            .lines()
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
    }
}

async fn replay(client: &mut TestClient, request_id: &str, target: &str) -> Replay {
    client.send(replay_request(request_id, target)).await;
    let mut chunks = Vec::new();
    loop {
        let message = client.receive().await;
        match message["type"].as_str().unwrap() {
            "pane.terminal.replay.chunk" => chunks.push(message),
            "pane.terminal.replay.end" => return Replay { chunks, end: message },
            other => panic!("重播中收到 {other}:{message}"),
        }
    }
}

/// 去掉 CSI、OSC 與單字元跳脫序列。
fn strip_escapes(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut result = String::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('[') => {
                for next in characters.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(next) = characters.next() {
                    if next == '\u{7}' || (next == '\u{1b}' && characters.next() == Some('\\')) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    result
}

fn expected_rows(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
    range.map(|number| line_text(number).trim_end().to_owned()).collect()
}

// MARK: - 測試

async fn replay_has_history_then_screen_in_order_without_duplicates() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;
    open_and_drain(&mut client, "t1", "scroll-100-1").await;

    let replay = replay(&mut client, "p1", "scroll-100-1").await;

    // 第 1..88 行是捲出畫面的歷史，89..100 行是目前畫面；每行剛好一次、依序。
    assert_eq!(replay.text_lines(), expected_rows(1..=100));
    assert_eq!(replay.end["type"], "pane.terminal.replay.end");
    assert_eq!(replay.end["request_id"], "p1");
    assert_eq!(replay.end["history_lines"], 88);
    assert_eq!(replay.end["width"], WIDTH);
    assert_eq!(replay.end["height"], HEIGHT);
    assert_eq!(replay.end["chunks"], replay.chunks.len());
}

async fn replay_is_split_into_64_kib_chunks_with_an_end_marker() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;
    open_and_drain(&mut client, "t1", "scroll-3000-10").await;

    let replay = replay(&mut client, "p1", "scroll-3000-10").await;

    let sizes: Vec<usize> = replay
        .chunks
        .iter()
        .map(|chunk| {
            base64::engine::general_purpose::STANDARD
                .decode(chunk["bytes"].as_str().unwrap())
                .unwrap()
                .len()
        })
        .collect();
    assert!(sizes.len() >= 3, "3000 行應該超過兩個分塊:{sizes:?}");
    assert!(
        sizes[..sizes.len() - 1].iter().all(|size| *size == CHUNK_BYTES),
        "除了最後一塊都是 64 KiB:{sizes:?}"
    );
    assert!((1..=CHUNK_BYTES).contains(sizes.last().unwrap()));
    let indexes: Vec<i64> = replay.chunks.iter().map(|chunk| chunk["index"].as_i64().unwrap()).collect();
    assert_eq!(indexes, (0..sizes.len() as i64).collect::<Vec<_>>());
    assert!(
        replay
            .chunks
            .iter()
            .all(|chunk| chunk["request_id"] == "p1" && chunk["width"] == WIDTH && chunk["height"] == HEIGHT)
    );
    assert_eq!(replay.end["chunks"], sizes.len());
    // 分塊接起來就是完整內容。
    assert_eq!(replay.text_lines(), expected_rows(1..=3000));
}

async fn history_beyond_ten_thousand_lines_drops_the_oldest() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;
    // 共 10512 行:viewport 12 行,捲出去 10500 行，只留最近 10000 行。
    open_and_drain(&mut client, "t1", "scroll-10512-10").await;

    let replay = replay(&mut client, "p1", "scroll-10512-10").await;

    assert_eq!(replay.end["history_lines"], HISTORY_LIMIT);
    assert_eq!(replay.text_lines(), expected_rows(501..=10512));
}

async fn output_scrolling_more_than_a_screen_between_frames_leaves_a_gap() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;
    // herdr 只送最新畫面:兩個畫面更新之間捲過一整個畫面以上的行(第 13 到 88 行)從沒送過，model 無從補回。
    open_and_drain(&mut client, "t1", "scroll-100-50").await;

    let replay = replay(&mut client, "p1", "scroll-100-50").await;

    assert_eq!(replay.end["history_lines"], 0);
    assert_eq!(replay.text_lines(), expected_rows(89..=100));
}

async fn replay_carries_cursor_and_input_modes() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;
    open_and_drain(&mut client, "t1", "modes").await;

    let replay = replay(&mut client, "p1", "modes").await;

    let end = &replay.end;
    assert_eq!(end["cursor_row"], 4);
    assert_eq!(end["cursor_column"], 6);
    assert_eq!(end["cursor_visible"], false);
    assert_eq!(end["mouse_mode"], "click");
    assert_eq!(end["mouse_encoding"], "sgr");
    assert_eq!(end["bracketed_paste"], true);
    assert_eq!(end["alt_screen"], false);
    assert_eq!(end["application_cursor"], false);
    // 重播的 bytes 本身也還原這些模式與游標，app 的 terminal 餵進去就是同一個狀態。
    let text = String::from_utf8(replay.bytes()).unwrap();
    for sequence in ["\x1b[?1000h", "\x1b[?1006h", "\x1b[?2004h", "\x1b[5;7H", "\x1b[?25l"] {
        assert!(text.contains(sequence), "缺 {sequence:?}:{text:?}");
    }
    assert!(text.contains("hello"));
}

async fn model_outlives_the_connection_and_a_read_only_device_can_replay() {
    let harness = Harness::start().await;
    let mut controller = harness.client().await;
    open_and_drain(&mut controller, "t1", "scroll-40-4").await;
    controller.send(json!({"type": "pane.terminal.close", "stream_id": "t1"})).await;
    drop(controller);

    // app 斷線重連:另一條連線(唯讀裝置)讀得到同一份歷史。
    let mut reconnected = harness.read_only_client().await;
    let replay = replay(&mut reconnected, "p1", "scroll-40-4").await;

    assert_eq!(replay.text_lines(), expected_rows(1..=40));
}

async fn closed_pane_releases_its_model() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;
    open_and_drain(&mut client, "t1", "scroll-30-3").await;
    open_and_drain(&mut client, "t2", "scroll-30-3-exit").await;

    // 還活著的 Pane 照常重播;herdr 回報 exited 的 Pane 已釋放，不再有 model。
    let alive = replay(&mut client, "p1", "scroll-30-3").await;
    let released = client.request(replay_request("p2", "scroll-30-3-exit")).await;

    assert_eq!(alive.text_lines(), expected_rows(1..=30));
    assert_eq!(released["type"], "error");
    assert_eq!(released["request_id"], "p2");
    assert_eq!(released["code"], "invalid_message");
}

async fn unknown_or_invalid_target_is_an_error() {
    let harness = Harness::start().await;
    let mut client = harness.client().await;

    let unknown = client.request(replay_request("p1", "w1:p1")).await;
    let invalid = client.request(replay_request("p2", "--help")).await;

    assert_eq!(
        (unknown["type"].as_str(), unknown["code"].as_str(), unknown["request_id"].as_str()),
        (Some("error"), Some("invalid_message"), Some("p1"))
    );
    assert_eq!(
        (invalid["type"].as_str(), invalid["code"].as_str(), invalid["request_id"].as_str()),
        (Some("error"), Some("invalid_message"), Some("p2"))
    );
}

async fn replay_before_handshake_requires_handshake() {
    let harness = Harness::start().await;
    let mut client = TestClient::connect(&harness.service).await;

    let reply = client.request(replay_request("p1", "w1:p1")).await;

    assert_eq!(reply["code"], "handshake_required");
}

async fn welcome_reports_terminal_replay() {
    let harness = Harness::start().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client.request(hello()).await;

    assert!(
        welcome["features"].as_array().unwrap().iter().any(|feature| feature == "terminal_replay"),
        "{welcome}"
    );
}

type TestCase = (&'static str, fn() -> Pin<Box<dyn Future<Output = ()>>>);

fn tests() -> Vec<TestCase> {
    vec![
        ("replay_has_history_then_screen_in_order_without_duplicates", || {
            Box::pin(replay_has_history_then_screen_in_order_without_duplicates())
        }),
        ("replay_is_split_into_64_kib_chunks_with_an_end_marker", || {
            Box::pin(replay_is_split_into_64_kib_chunks_with_an_end_marker())
        }),
        ("history_beyond_ten_thousand_lines_drops_the_oldest", || {
            Box::pin(history_beyond_ten_thousand_lines_drops_the_oldest())
        }),
        ("output_scrolling_more_than_a_screen_between_frames_leaves_a_gap", || {
            Box::pin(output_scrolling_more_than_a_screen_between_frames_leaves_a_gap())
        }),
        ("replay_carries_cursor_and_input_modes", || Box::pin(replay_carries_cursor_and_input_modes())),
        ("model_outlives_the_connection_and_a_read_only_device_can_replay", || {
            Box::pin(model_outlives_the_connection_and_a_read_only_device_can_replay())
        }),
        ("closed_pane_releases_its_model", || Box::pin(closed_pane_releases_its_model())),
        ("unknown_or_invalid_target_is_an_error", || Box::pin(unknown_or_invalid_target_is_an_error())),
        ("replay_before_handshake_requires_handshake", || {
            Box::pin(replay_before_handshake_requires_handshake())
        }),
        ("welcome_reports_terminal_replay", || Box::pin(welcome_reports_terminal_replay())),
    ]
}

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some(FAKE_HERDR) {
        return std::process::ExitCode::from(fake_herdr(&arguments[1..]) as u8);
    }
    let filters: Vec<&String> = arguments.iter().filter(|argument| !argument.starts_with('-')).collect();
    let selected: Vec<TestCase> = tests()
        .into_iter()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|filter| name.contains(filter.as_str())))
        .collect();
    println!("\nrunning {} tests", selected.len());
    let mut failures = Vec::new();
    for (name, test) in &selected {
        let outcome = std::panic::catch_unwind(|| {
            tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(test());
        });
        println!("test {name} ... {}", if outcome.is_ok() { "ok" } else { "FAILED" });
        if outcome.is_err() {
            failures.push(*name);
        }
    }
    println!("\ntest result: {} passed; {} failed", selected.len() - failures.len(), failures.len());
    if failures.is_empty() {
        std::process::ExitCode::SUCCESS
    } else {
        println!("failures: {failures:?}");
        std::process::ExitCode::FAILURE
    }
}

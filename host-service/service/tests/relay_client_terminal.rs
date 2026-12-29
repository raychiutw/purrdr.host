//! 中繼 client 的終端機:只用 client 的公開介面,對面是行程內真的主機服務加假中繼。
//!
//! 假的 herdr CLI 就是這支測試執行檔本身(`fake-herdr` 參數),所以不用 libtest(`harness = false`)。
//! Pane 名稱就是劇本:`history` 逐行捲動,`missing` 是主機上沒有 herdr,其他回放 herdr 的錄製檔。

mod support;

use std::future::Future;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_relay_client::{ChatId, Connection, Error, PaneId, Scroll, ScrollDirection, ScrollSource, Terminal, TerminalEnd, TerminalEvent, TerminalSize};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, HANG_LIMIT, recorded};
use tempfile::TempDir;

const FAKE_HERDR: &str = "fake-herdr";
const ECHO: &str = "01-handshake-echo-release";
const TAKEN: &str = "06-takeover-A";
const IN_USE: &str = "06-takeover-B";
const NOT_FOUND: &str = "13-not-found-control";
const HISTORY: &str = "history";
const MISSING: &str = "missing";
/// 沒有 Agent 的 Pane;回放同一份錄製檔。
const PLAIN: &str = "09-plain-terminal";
const SIZE: TerminalSize = TerminalSize { columns: 40, rows: 12 };
const HISTORY_ROWS: usize = 3;
const HISTORY_LINES: usize = 6;

fn recording(name: &str) -> Vec<Value> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/herdr-0.9.5/session-control");
    std::fs::read_to_string(directory.join(format!("{name}.stdout.ndjson")))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// 每個畫面更新往下捲一行,整個畫面重畫。
fn scrolling() -> Vec<Value> {
    let frames = (HISTORY_ROWS..=HISTORY_LINES).enumerate().map(|(index, last)| {
        let rows: String = (0..HISTORY_ROWS)
            .map(|row| format!("\x1b[{};1Hline {} of the build log\x1b[K", row + 1, last + 1 + row - HISTORY_ROWS))
            .collect();
        json!({"type": "terminal.frame", "seq": index + 1, "width": 40, "height": HISTORY_ROWS, "full": index == 0, "encoding": "ansi",
               "bytes": STANDARD.encode(rows)})
    });
    frames.chain([json!({"type": "terminal.closed", "reason": "detached"})]).collect()
}

/// `fake-herdr <紀錄檔> terminal session control|observe <Pane> …`;參數與 stdin 都寫進紀錄檔。
fn fake_herdr(arguments: &[String]) -> u8 {
    let (log_path, arguments) = arguments.split_first().unwrap();
    let log = |line: String| {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log_path).unwrap();
        writeln!(file, "{line}").unwrap();
    };
    log(format!("args {}", arguments.join(" ")));
    let print = |line: &Value| {
        let mut stdout = std::io::stdout();
        writeln!(stdout, "{line}").unwrap();
        stdout.flush().unwrap();
    };
    let lines = match arguments[3].as_str() {
        MISSING => {
            eprintln!("sh: herdr: command not found");
            return 127;
        }
        HISTORY => scrolling(),
        PLAIN => recording(ECHO),
        name => recording(name),
    };
    let (last, frames) = lines.split_last().unwrap();
    frames.iter().for_each(print);
    if last["reason"] == "detached" {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            log(format!("stdin {line}"));
        }
        log("released".to_owned());
    }
    print(last);
    0
}

struct Panes {
    host: RelayHost,
    log: PathBuf,
    _directory: TempDir,
}

impl Panes {
    async fn start() -> Panes {
        let names = [ECHO, TAKEN, IN_USE, NOT_FOUND, HISTORY, MISSING];
        let agent = |pane: &&str| json!({"pane_id": pane, "workspace_id": "w1", "tab_id": pane, "agent": "claude", "agent_status": "idle"});
        let tab = |pane: &&str| json!({"tab_id": pane, "workspace_id": "w1", "label": pane});
        let snapshot = json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
            "workspaces": [{"workspace_id": "w1", "label": "ledger"}],
            "tabs": names.iter().map(tab).collect::<Vec<_>>(),
            "agents": names.iter().map(agent).collect::<Vec<_>>(),
        }}});
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await;
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("herdr.log");
        let arguments = vec![FAKE_HERDR.to_owned(), log.to_string_lossy().into_owned()];
        let host = RelayHost::start_with(herdr, move |config| HostServiceConfig {
            herdr_cli: HerdrCli::at_path(std::env::current_exe().unwrap(), arguments.clone()),
            ..config
        })
        .await;
        Panes {
            host,
            log,
            _directory: directory,
        }
    }

    fn logged(&self, prefix: &str) -> Vec<String> {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        log.lines().filter_map(|line| line.strip_prefix(prefix)).map(str::to_owned).collect()
    }

    fn typed(&self) -> Vec<Value> {
        self.logged("stdin ").iter().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// 等到紀錄檔有 `count` 行以 `prefix` 開頭。
    async fn wait_for(&self, prefix: &str, count: usize) {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while self.logged(prefix).len() < count {
            assert!(tokio::time::Instant::now() < deadline, "等不到 {count} 行 {prefix}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}

async fn chat(connection: &Connection, name: &str) -> ChatId {
    let chats = within(connection.chats()).await.unwrap();
    chats.into_iter().find(|chat| chat.name == name).unwrap().id
}

async fn open(connection: &Connection, name: &str) -> Terminal {
    within(connection.open_terminal(&chat(connection, name).await, SIZE)).await.unwrap()
}

async fn next(terminal: &mut Terminal) -> TerminalEvent {
    within(terminal.next()).await.expect("還沒結束")
}

/// 直到結束;回原因。
async fn end(terminal: &mut Terminal) -> TerminalEnd {
    loop {
        if let TerminalEvent::Closed(end) = next(terminal).await {
            assert_eq!(within(terminal.next()).await, None, "結束之後沒有別的");
            return end;
        }
    }
}

fn output(recorded: &Value) -> TerminalEvent {
    TerminalEvent::Output {
        size: SIZE,
        bytes: STANDARD.decode(recorded["bytes"].as_str().unwrap()).unwrap(),
    }
}

/// 收下錄製檔的全部畫面;主機已經記下畫面時前面先有重播。
async fn read_recording(terminal: &mut Terminal) {
    let mut event = next(terminal).await;
    if matches!(event, TerminalEvent::Replay { .. }) {
        event = next(terminal).await;
    }
    let recording = recording(ECHO);
    let mut frames = recording.iter().filter(|line| line["type"] == "terminal.frame");
    assert_eq!(event, output(frames.next().unwrap()));
    for recorded in frames {
        assert_eq!(next(terminal).await, output(recorded));
    }
}

fn typed(text: &str) -> Value {
    json!({"type": "terminal.input", "bytes": STANDARD.encode(text)})
}

async fn a_terminal_shows_its_screen_and_takes_keys_until_it_is_let_go(way: Way) {
    let panes = Panes::start().await;
    let connection = panes.host.connect(way).await;
    let mut terminal = open(&connection, ECHO).await;
    assert!(!terminal.is_read_only());
    read_recording(&mut terminal).await;

    terminal.input(b"ls\r").unwrap();
    terminal.resize(TerminalSize { columns: 60, rows: 999 }).unwrap();
    let up = Scroll {
        direction: ScrollDirection::Up,
        lines: 2,
        column: 3,
        row: 4,
        source: ScrollSource::Wheel,
    };
    terminal.scroll(up).unwrap();
    terminal
        .scroll(Scroll {
            source: ScrollSource::PageKey,
            ..up
        })
        .unwrap();
    drop(terminal);

    panes.wait_for("released", 1).await;
    let scrolled = |source: &str| json!({"type": "terminal.scroll", "direction": "up", "lines": 2, "source": source, "column": 3, "row": 4, "modifiers": 0});
    assert_eq!(
        panes.typed(),
        [
            typed("ls\r"),
            json!({"type": "terminal.resize", "cols": 60, "rows": 200, "cell_width_px": 0, "cell_height_px": 0}),
            scrolled("wheel"),
            scrolled("page_key"),
        ]
    );
}

async fn a_large_paste_arrives_whole_and_in_order(way: Way) {
    let panes = Panes::start().await;
    let connection = panes.host.connect(way).await;
    let terminal = open(&connection, ECHO).await;
    let pasted: Vec<u8> = (0..150_000_u32).map(|index| b'a' + (index % 23) as u8).collect();

    terminal.input(&pasted).unwrap();
    drop(terminal);

    panes.wait_for("released", 1).await;
    let received = panes.typed();
    let received = received.iter().flat_map(|line| STANDARD.decode(line["bytes"].as_str().unwrap()).unwrap());
    assert!(received.eq(pasted));
}

async fn reopening_a_terminal_replays_what_scrolled_away(way: Way) {
    let panes = Panes::start().await;
    let connection = panes.host.connect(way).await;
    let mut terminal = open(&connection, HISTORY).await;
    let shown = |event: TerminalEvent| match event {
        TerminalEvent::Replay { bytes, .. } | TerminalEvent::Output { bytes, .. } => String::from_utf8(bytes).unwrap(),
        TerminalEvent::Closed(end) => panic!("不該結束:{end:?}"),
    };
    let last = format!("line {HISTORY_LINES} of the build log");
    while !shown(next(&mut terminal).await).contains(&last) {}
    drop(terminal);
    panes.wait_for("released", 1).await;

    let mut terminal = open(&connection, HISTORY).await;
    let replay = next(&mut terminal).await;

    assert!(matches!(replay, TerminalEvent::Replay { full_screen: false, .. }), "{replay:?}");
    let replayed = shown(replay);
    for line in 1..=HISTORY_LINES {
        assert!(replayed.contains(&format!("line {line} of the build log")), "少了第 {line} 行:{replayed:?}");
    }
}

async fn a_terminal_that_ends_says_why(way: Way) {
    let panes = Panes::start().await;
    let connection = panes.host.connect(way).await;
    for (name, reason) in [
        (TAKEN, TerminalEnd::TakenOver),
        (IN_USE, TerminalEnd::InUse),
        (NOT_FOUND, TerminalEnd::NotFound),
        (MISSING, TerminalEnd::HerdrMissing),
    ] {
        let mut terminal = open(&connection, name).await;
        assert_eq!(end(&mut terminal).await, reason, "{name}");
        within(async {
            while terminal.input(b"x").is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert_eq!(terminal.input(b"x"), Err(Error::TerminalClosed));
    }

    let in_use = chat(&connection, IN_USE).await;
    drop(within(connection.take_over_terminal(&in_use, SIZE)).await.unwrap());
    panes.wait_for("args ", 5).await;
    let opened = panes.logged("args ");
    assert_eq!(opened.iter().filter(|arguments| arguments.ends_with(" --takeover")).count(), 1, "{opened:?}");
}

async fn a_read_only_device_sees_the_terminal_but_cannot_touch_it(way: Way) {
    let panes = Panes::start().await;
    let connection = panes.host.connect_read_only(way).await;
    let mut terminal = open(&connection, ECHO).await;

    assert!(terminal.is_read_only());
    read_recording(&mut terminal).await;
    assert_eq!(terminal.input(b"ls\r"), Err(Error::ReadOnly));
    assert_eq!(terminal.resize(SIZE), Err(Error::ReadOnly));
    assert!(panes.logged("args ")[0].starts_with("terminal session observe"));
}

async fn a_pane_without_an_agent_opens_its_terminal_too(way: Way) {
    let panes = Panes::start().await;
    let connection = panes.host.connect(way).await;
    let chats = within(connection.chats()).await.unwrap();
    assert!(chats.iter().all(|chat| chat.name != PLAIN), "沒有聊天");
    let pane = PaneId::from(PLAIN.to_owned());

    let mut terminal = within(connection.open_pane_terminal(&pane, SIZE)).await.unwrap();
    read_recording(&mut terminal).await;
    terminal.input(b"ls\r").unwrap();
    drop(terminal);
    panes.wait_for("released", 1).await;
    assert_eq!(panes.typed(), [typed("ls\r")]);

    drop(within(connection.take_over_pane_terminal(&pane, SIZE)).await.unwrap());
    panes.wait_for("args ", 2).await;
    let opened = panes.logged("args ");
    assert!(
        opened
            .iter()
            .all(|arguments| arguments.starts_with(&format!("terminal session control {PLAIN}"))),
        "{opened:?}"
    );
    assert_eq!(
        opened.iter().map(|arguments| arguments.ends_with(" --takeover")).collect::<Vec<_>>(),
        [false, true]
    );

    let watcher = panes.host.connect_read_only(way).await;
    let seen = within(watcher.open_pane_terminal(&pane, SIZE)).await.unwrap();
    assert_eq!(seen.input(b"x"), Err(Error::ReadOnly));
}

async fn a_terminal_survives_a_drop_but_not_a_host_that_restarted(way: Way) {
    let mut panes = Panes::start().await;
    let connection = panes.host.connect(way).await;
    let mut terminal = open(&connection, ECHO).await;
    read_recording(&mut terminal).await;

    panes.host.drop_client().await;
    if way != Way::Relay {
        assert_eq!(end(&mut terminal).await, TerminalEnd::Interrupted, "沒有接回");
        terminal = open(&connection, ECHO).await;
        read_recording(&mut terminal).await;
    }
    terminal.input(b"during the drop").unwrap();
    panes.wait_for("stdin ", 1).await;
    assert_eq!(panes.typed(), [typed("during the drop")]);

    panes.host = panes.host.restart().await;
    assert_eq!(end(&mut terminal).await, TerminalEnd::Interrupted);

    let mut again = open(&connection, ECHO).await;
    read_recording(&mut again).await;
    again.input(b"after").unwrap();
    panes.wait_for("stdin ", 2).await;
    assert_eq!(panes.typed(), [typed("during the drop"), typed("after")], "舊的輸入不重送");
}

type Test = fn(Way) -> Pin<Box<dyn Future<Output = ()>>>;

fn tests() -> Vec<(String, Way, Test)> {
    let tests: Vec<(&str, Test)> = vec![
        ("a_terminal_shows_its_screen_and_takes_keys_until_it_is_let_go", |way| {
            Box::pin(a_terminal_shows_its_screen_and_takes_keys_until_it_is_let_go(way))
        }),
        ("a_large_paste_arrives_whole_and_in_order", |way| {
            Box::pin(a_large_paste_arrives_whole_and_in_order(way))
        }),
        ("reopening_a_terminal_replays_what_scrolled_away", |way| {
            Box::pin(reopening_a_terminal_replays_what_scrolled_away(way))
        }),
        ("a_terminal_that_ends_says_why", |way| Box::pin(a_terminal_that_ends_says_why(way))),
        ("a_read_only_device_sees_the_terminal_but_cannot_touch_it", |way| {
            Box::pin(a_read_only_device_sees_the_terminal_but_cannot_touch_it(way))
        }),
        ("a_pane_without_an_agent_opens_its_terminal_too", |way| {
            Box::pin(a_pane_without_an_agent_opens_its_terminal_too(way))
        }),
        ("a_terminal_survives_a_drop_but_not_a_host_that_restarted", |way| {
            Box::pin(a_terminal_survives_a_drop_but_not_a_host_that_restarted(way))
        }),
    ];
    let over = |way: Way| tests.iter().map(move |(name, test)| (format!("{way:?}::{name}"), way, *test));
    Way::ALL.iter().copied().flat_map(over).collect()
}

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some(FAKE_HERDR) {
        return std::process::ExitCode::from(fake_herdr(&arguments[1..]));
    }
    let filters: Vec<&String> = arguments.iter().filter(|argument| !argument.starts_with('-')).collect();
    let selected: Vec<(String, Way, Test)> = tests()
        .into_iter()
        .filter(|(name, ..)| filters.is_empty() || filters.iter().any(|filter| name.contains(filter.as_str())))
        .collect();
    println!("\nrunning {} tests", selected.len());
    let mut failures = Vec::new();
    for (name, way, test) in &selected {
        let outcome = std::panic::catch_unwind(|| {
            tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(test(*way));
        });
        println!("test {name} ... {}", if outcome.is_ok() { "ok" } else { "FAILED" });
        if outcome.is_err() {
            failures.push(name);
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

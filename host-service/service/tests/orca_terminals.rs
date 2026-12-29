use std::collections::HashSet;
use std::time::Duration;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::support::fake_orca::{Answer, FakeOrca};
use crate::support::{HANG_LIMIT, TestClient, TestHostService, start_service_paired_with_orca, unique_socket};

const PANE_KEY: &str = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
const PANE: &str = "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da";
const SESSION: &str = "root-t";

async fn orca_with_a_terminal() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_terminal(PANE_KEY, SESSION);
    orca
}

async fn connect(service: &TestHostService, token: &str) -> TestClient {
    let mut client = TestClient::connect_with_token(service, Some(token)).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
        "accepts_agent_sources": true, "accepts_herdr_state": true});
    assert_eq!(client.request(hello).await["type"], "welcome");
    client
}

async fn app(orca: &FakeOrca) -> (TestHostService, TestClient) {
    let service = start_service_paired_with_orca(unique_socket(), orca, None, None).await;
    let mut client = connect(&service, &service.device_token).await;
    agent_until(&mut client, |agent| offers(agent, "terminal")).await;
    (service, client)
}

async fn agent_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let mut agent = Value::Null;
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        let mut agents = list["agents"].as_array().into_iter().flatten();
        agent = agents.find(|agent| agent["pane_id"] == PANE).cloned().unwrap_or_default();
        if condition(&agent) {
            return agent;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("終端機 Agent 沒有變成預期的樣子:{agent}");
}

fn offers(agent: &Value, capability: &str) -> bool {
    agent["capabilities"].as_array().is_some_and(|offered| offered.contains(&json!(capability)))
}

#[tokio::test]
async fn a_terminal_agent_is_listed_by_its_pane_with_what_it_can_do() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;

    let agent = agent_until(&mut client, |_| true).await;

    assert_eq!(
        agent,
        json!({"pane_id": PANE, "workspace_id": "", "tab_id": "", "agent": "codex", "status": "working", "title": "終端機",
            "title_is_default": false, "session_title": "終端機", "cwd": "/Users/demo/Projects/seed-list",
            "session": {"source": "orca", "agent": "codex", "kind": "id", "value": SESSION},
            "source": "orca", "source_name": "Orca", "capabilities": ["terminal", "answer"]})
    );
}

#[tokio::test]
async fn terminal_agents_are_listed_before_orca_has_opened_any_chat() {
    let orca = orca_with_a_terminal().await;
    orca.refuse_with("agentSession.subscribeStatus", "structured_agent_session_unsupported");

    let (_service, mut client) = app(&orca).await;

    orca.refuse(None);
    orca.open_chat("root-later", "session-later");
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        let mut agents = list["agents"].as_array().unwrap().iter();
        if agents.any(|agent| agent["pane_id"] == "orca:root-later" && offers(agent, "read") && agent["status"] != "unknown") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("之後開的 chat 沒有出現狀態");
}

#[tokio::test]
async fn every_pane_id_is_one_the_push_backend_accepts() {
    let orca = orca_with_a_terminal().await;
    let other = PANE_KEY.replace("cc", "dd");
    orca.open_terminal(&other, "root-u");
    let long = "bot-group-".to_owned() + &"x".repeat(118);
    let chats = ["0b9d4f0e-6c1a-4e57-9a51-7d2f3c4b5a69", &long, &long.replace("xx", "yy")];
    for (index, chat) in chats.iter().enumerate() {
        orca.open_chat(chat, &format!("session-{index}"));
    }
    let service = start_service_paired_with_orca(unique_socket(), &orca, None, None).await;
    let mut client = connect(&service, &service.device_token).await;

    let mut list = Value::Null;
    while list["agents"].as_array().is_none_or(Vec::is_empty) {
        list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
    }

    let pane_ids: HashSet<&str> = list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|agent| agent["pane_id"].as_str().unwrap())
        .collect();
    assert_eq!(pane_ids.len(), 5, "{pane_ids:?}");
    assert!(pane_ids.contains("orca:0b9d4f0e-6c1a-4e57-9a51-7d2f3c4b5a69"), "{pane_ids:?}");
    for pane_id in pane_ids {
        let is_accepted = |character: char| character.is_ascii_alphanumeric() || ":_.-".contains(character);
        assert!((1..=64).contains(&pane_id.len()) && pane_id.chars().all(is_accepted), "{pane_id}");
    }
}

#[tokio::test]
async fn a_terminal_agents_status_is_what_orca_says_or_unknown() {
    let orca = orca_with_a_terminal().await;
    let mut expected_states = Vec::new();

    for (index, (state, expected)) in [
        (json!("waiting"), "blocked"),
        (json!("done"), "done"),
        (json!("blocked"), "blocked"),
        (json!("paused"), "unknown"),
        (json!("working"), "working"),
        (json!(null), "unknown"),
    ]
    .into_iter()
    .enumerate()
    {
        orca.open_terminal(
            &format!("5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e40{index}:00000000-0000-4000-8000-0000000000cc"),
            &format!("root-s{index}"),
        );
        let title = format!("狀態 {index}");
        orca.change_row(&format!("root-s{index}"), json!({"state": state, "orcaSessionId": null, "title": title}));
        expected_states.push((title, expected));
    }
    let service = start_service_paired_with_orca(unique_socket(), &orca, None, None).await;
    let mut client = connect(&service, &service.device_token).await;
    agent_until(&mut client, |agent| offers(agent, "terminal")).await;

    let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;

    for (title, expected) in expected_states {
        let agent = list["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|agent| agent["title"] == title.as_str())
            .unwrap();
        assert_eq!(agent["status"], expected, "{agent}");
        assert_eq!(agent.get("session"), None);
    }
}

struct Screen {
    term: Term<VoidListener>,
    parser: Processor,
}

struct Size(usize, usize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.1
    }

    fn screen_lines(&self) -> usize {
        self.1
    }

    fn columns(&self) -> usize {
        self.0
    }
}

impl Screen {
    fn new() -> Self {
        Screen {
            term: Term::new(Config::default(), &Size(80, 24), VoidListener),
            parser: Processor::new(),
        }
    }

    fn apply(&mut self, frame: &Value) {
        assert_eq!(frame["type"], "pane.terminal.frame", "{frame}");
        let size = (frame["width"].as_u64().unwrap() as usize, frame["height"].as_u64().unwrap() as usize);
        if size != (self.term.columns(), self.term.screen_lines()) {
            self.term.resize(Size(size.0, size.1));
        }
        self.parser.advance(&mut self.term, &STANDARD.decode(frame["bytes"].as_str().unwrap()).unwrap());
    }

    fn size(&self) -> (usize, usize) {
        (self.term.columns(), self.term.screen_lines())
    }

    fn text(&self) -> Vec<String> {
        let row = |line: usize| {
            let row = &self.term.grid()[Line(line as i32)];
            let text: String = (0..self.term.columns()).map(|column| row[Column(column)].c).collect();
            text.trim_end().to_owned()
        };
        (0..self.term.screen_lines()).map(row).collect()
    }
}

async fn open(client: &mut TestClient, stream: &str) -> Value {
    client
        .request(json!({"type": "pane.terminal.open", "request_id": stream, "target": PANE, "columns": 100, "rows": 50}))
        .await
}

async fn show_until(client: &mut TestClient, screen: &mut Screen, line: &str) {
    while !screen.text().iter().any(|text| text == line) {
        screen.apply(&client.receive().await);
    }
}

async fn wait_until(condition: impl Fn() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("等不到:{what}");
}

fn input(stream: &str, text: &str) -> Value {
    json!({"type": "pane.terminal.input", "stream_id": stream, "bytes": STANDARD.encode(text)})
}

#[tokio::test]
async fn the_screen_is_restored_from_the_snapshot_and_follows_the_output() {
    let orca = orca_with_a_terminal().await;
    orca.print(PANE_KEY, "第一行\r\n\r\n第三行");
    let (_service, mut client) = app(&orca).await;
    let mut screen = Screen::new();

    let opened = open(&mut client, "t").await;
    assert_eq!(
        opened,
        json!({"type": "pane.terminal.open.result", "request_id": "t", "stream_id": "t", "read_only": false})
    );
    let first = client.receive().await;
    assert_eq!((&first["seq"], &first["full"], &first["stream_id"]), (&json!(1), &json!(true), &json!("t")));
    screen.apply(&first);
    assert_eq!(screen.size(), (100, 50));
    assert_eq!(screen.text()[..4], ["第 一 行", "", "第 三 行", ""]);

    orca.print(PANE_KEY, "\r\nready");
    let update = client.receive().await;
    assert_eq!((&update["seq"], &update["full"]), (&json!(2), &json!(false)));
    screen.apply(&update);
    assert_eq!(screen.text()[..4], ["第 一 行", "", "第 三 行", "ready"]);

    orca.resize_terminal(PANE_KEY, 60, 8);
    show_until(&mut client, &mut screen, "ready").await;
    while screen.size() != (60, 8) {
        screen.apply(&client.receive().await);
    }
    orca.restream(PANE_KEY, "重畫\r\nafter");
    show_until(&mut client, &mut screen, "after").await;
    assert_eq!(screen.text(), ["重 畫", "after", "", "", "", "", "", ""]);
}

#[tokio::test]
async fn typing_reaches_the_terminal_and_is_not_audited() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client) = app(&orca).await;
    let mut screen = Screen::new();
    open(&mut client, "t").await;
    show_until(&mut client, &mut screen, "").await;

    let euro = "€".as_bytes();
    client.send(input("t", "ls -la\r")).await;
    client
        .send(json!({"type": "pane.terminal.input", "stream_id": "t", "bytes": STANDARD.encode(&euro[..1])}))
        .await;
    client
        .send(json!({"type": "pane.terminal.input", "stream_id": "t", "bytes": STANDARD.encode(&euro[1..])}))
        .await;
    // 沒有滑鼠回報、不在 alternate screen:捲動由手機自己做,不送給終端機。
    client.send(scroll("t", "up", "wheel")).await;
    client.send(input("t", "\u{1b}[A")).await;
    wait_until(|| orca.typed(PANE_KEY) == "ls -la\r€\u{1b}[A", "打的字").await;

    let audit = service.audit_log();
    assert!(audit.contains("pane.terminal.open"), "{audit}");
    assert!(audit.contains(PANE), "{audit}");
    assert!(!audit.contains("ls -la"), "{audit}");

    client.send(json!({"type": "pane.terminal.close", "stream_id": "t"})).await;
    wait_until(|| orca.terminal_viewers(PANE_KEY) == (0, 0), "放開訂閱").await;
}

fn resize(stream: &str, columns: u64, rows: u64) -> Value {
    json!({"type": "pane.terminal.resize", "stream_id": stream, "columns": columns, "rows": rows})
}

fn scroll(stream: &str, direction: &str, source: &str) -> Value {
    json!({"type": "pane.terminal.scroll", "stream_id": stream, "direction": direction, "lines": 3, "column": 4, "row": 2, "source": source})
}

async fn sized(orca: &FakeOrca, size: (u64, u64)) {
    wait_until(|| orca.terminal_size(PANE_KEY) == size, "終端機尺寸").await;
}

async fn close(client: &mut TestClient, stream: &str) {
    client.send(json!({"type": "pane.terminal.close", "stream_id": stream})).await;
}

#[tokio::test]
async fn the_terminal_takes_the_size_of_the_app_that_types_and_goes_back_when_it_leaves() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;

    open(&mut client, "t").await;
    sized(&orca, (100, 50)).await;
    client.send(resize("t", 30, 10)).await;
    sized(&orca, (30, 10)).await;
    close(&mut client, "t").await;
    sized(&orca, (40, 6)).await;

    open(&mut client, "again").await;
    sized(&orca, (100, 50)).await;
    drop(client);
    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn the_screen_follows_the_new_size() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    let mut screen = Screen::new();
    open(&mut client, "t").await;

    screen.apply(&client.receive().await);
    while screen.size() != (100, 50) {
        screen.apply(&client.receive().await);
    }
}

#[tokio::test]
async fn the_app_that_asked_last_decides_the_size_until_it_leaves() {
    let orca = orca_with_a_terminal().await;
    let (service, mut first) = app(&orca).await;
    let mut second = connect(&service, &service.device_token).await;

    open(&mut first, "a").await;
    sized(&orca, (100, 50)).await;
    open(&mut second, "b").await;
    second.send(resize("b", 30, 10)).await;
    sized(&orca, (30, 10)).await;

    close(&mut second, "b").await;
    sized(&orca, (100, 50)).await;
    close(&mut first, "a").await;
    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn the_computer_keeps_the_size_once_it_takes_the_terminal_back() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    open(&mut client, "t").await;
    sized(&orca, (100, 50)).await;

    orca.take_back(PANE_KEY);
    client.send(resize("t", 30, 10)).await;
    client.send(input("t", "x")).await;
    wait_until(|| !orca.requests("terminal.updateViewport").is_empty(), "送出新尺寸").await;
    wait_until(|| orca.typed(PANE_KEY) == "x", "打的字").await;

    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
    assert!(
        orca.requests("terminal.updateViewport")
            .iter()
            .all(|request| request["params"]["claim"].is_null())
    );
}

#[tokio::test]
async fn a_size_left_on_the_computer_by_a_lost_connection_is_restored_on_reconnect() {
    let mut orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    open(&mut client, "t").await;
    sized(&orca, (100, 50)).await;

    orca.stop().await;
    orca.listen().await;

    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn the_computer_gets_its_size_back_before_the_host_service_ends() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client) = app(&orca).await;
    open(&mut client, "t").await;
    sized(&orca, (100, 50)).await;

    service.service.restore_terminals().await;

    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
}

fn saved_record(service: &TestHostService) -> String {
    std::fs::read_to_string(service.state_path.join("orca-fitted-terminals.json")).unwrap_or_default()
}

/// 開著終端機、已經排成手機尺寸,畫面也收到了。
async fn fitted(orca: &FakeOrca) -> (TestHostService, TestClient, Screen) {
    let (service, mut client) = app(orca).await;
    open(&mut client, "t").await;
    let mut screen = Screen::new();
    resized(&mut client, &mut screen, (100, 50)).await;
    (service, client, screen)
}

async fn resized(client: &mut TestClient, screen: &mut Screen, size: (usize, usize)) {
    screen.apply(&client.receive().await);
    while screen.size() != size {
        screen.apply(&client.receive().await);
    }
}

#[tokio::test]
async fn leaving_after_the_computer_took_the_terminal_back_leaves_its_choice_alone() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, mut screen) = fitted(&orca).await;

    orca.take_back(PANE_KEY);
    resized(&mut client, &mut screen, (40, 6)).await;
    close(&mut client, "t").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY) == (0, 0), "放開訂閱").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.requests("terminal.setDisplayMode"), Vec::<Value>::new());
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn leaving_after_another_phone_chose_a_size_leaves_it_alone() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, mut screen) = fitted(&orca).await;

    orca.resize_terminal(PANE_KEY, 77, 20);
    resized(&mut client, &mut screen, (77, 20)).await;
    close(&mut client, "t").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY) == (0, 0), "放開訂閱").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.terminal_size(PANE_KEY), (77, 20));
    assert_eq!(orca.requests("terminal.setDisplayMode"), Vec::<Value>::new());
}

#[tokio::test]
async fn a_terminal_that_changed_its_handle_still_gets_its_size_back() {
    let orca = orca_with_a_terminal().await;
    let (_service, _client, _screen) = fitted(&orca).await;

    orca.renew_handle(PANE_KEY, "term_2");
    orca.end_subscriptions(PANE_KEY);

    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn a_restore_orca_refused_is_tried_again_right_away() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client, _screen) = fitted(&orca).await;

    orca.refuse_once("terminal.setDisplayMode");
    close(&mut client, "t").await;

    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn a_restore_that_keeps_failing_is_kept_for_the_next_connection() {
    let mut orca = orca_with_a_terminal().await;
    let (service, mut client, _screen) = fitted(&orca).await;

    orca.refuse_with("terminal.setDisplayMode", "runtime_error");
    close(&mut client, "t").await;
    wait_until(|| orca.requests("terminal.setDisplayMode").len() >= 2, "重試").await;
    assert!(saved_record(&service).contains(PANE_KEY));
    orca.refuse(None);
    orca.stop().await;
    orca.listen().await;

    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn an_incomplete_terminal_list_does_not_forget_the_size_to_restore() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, _screen) = fitted(&orca).await;

    orca.truncate_terminal_list(true);
    close(&mut client, "t").await;
    // 等的是這個終端機自己的還原做完。
    service.service.restore_terminals().await;

    assert!(saved_record(&service).contains(PANE_KEY));
    assert_eq!(orca.requests("terminal.setDisplayMode"), Vec::<Value>::new());
}

#[tokio::test]
async fn a_phone_that_fails_to_open_as_the_last_one_leaves_still_restores_the_size() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, _screen) = fitted(&orca).await;

    orca.hold_next_reply("terminal.subscribe");
    close(&mut client, "t").await;
    wait_until(|| orca.requests("terminal.subscribe").len() == 2, "離開後看一眼").await;
    let listed = orca.requests("terminal.list").len();
    orca.refuse_once("terminal.list");
    orca.hold_next_reply("terminal.list");
    open(&mut client, "again").await;
    wait_until(|| orca.requests("terminal.list").len() > listed, "新的手機查清單").await;
    // 前一支看完時新的手機還在開,留給它。
    orca.release_held("terminal.subscribe");
    wait_until(|| orca.terminal_viewers(PANE_KEY) == (0, 0), "放開唯讀訂閱").await;
    orca.release_held("terminal.list");
    service.service.restore_terminals().await;

    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn a_phone_that_opens_while_the_size_is_being_restored_keeps_its_record() {
    let mut orca = orca_with_a_terminal().await;
    let (service, mut client, _screen) = fitted(&orca).await;

    orca.stop().await;
    orca.hold_replies("terminal.setDisplayMode");
    orca.listen().await;
    wait_until(|| !orca.requests("terminal.setDisplayMode").is_empty(), "補還原").await;
    // 新的手機只看得到訂閱當下的畫面。
    orca.hold_terminal_events();
    agent_until(&mut client, |agent| offers(agent, "terminal")).await;
    open(&mut client, "again").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY).1 == 1, "新的訂閱").await;
    orca.release_held_replies();
    wait_until(|| orca.requests("terminal.setDisplayMode").len() == 2, "改回 auto").await;
    sized(&orca, (100, 50)).await;
    // 補還原做完之前,新的手機就離開了。
    let listed = orca.requests("terminal.list").len();
    orca.hold_next_reply("terminal.list");
    close(&mut client, "again").await;
    wait_until(|| orca.requests("terminal.list").len() > listed, "離開後查清單").await;
    orca.release_replies();
    service.service.restore_terminals().await;

    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn leaving_right_as_the_computer_takes_the_terminal_back_leaves_its_choice_alone() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, _screen) = fitted(&orca).await;

    orca.hold_terminal_events();
    orca.take_back(PANE_KEY);
    close(&mut client, "t").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.requests("terminal.setDisplayMode"), Vec::<Value>::new());
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn leaving_before_hearing_the_phone_size_is_back_still_restores_it() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, mut screen) = fitted(&orca).await;
    orca.resize_terminal(PANE_KEY, 77, 20);
    resized(&mut client, &mut screen, (77, 20)).await;

    orca.hold_terminal_events();
    orca.resize_terminal(PANE_KEY, 100, 50);
    close(&mut client, "t").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
}

#[tokio::test]
async fn a_terminal_opened_while_the_service_is_ending_is_refused() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client) = app(&orca).await;
    service.service.restore_terminals().await;

    open(&mut client, "t").await;
    let closed = client.receive().await;

    assert_eq!(
        (&closed["type"], &closed["ending"]),
        (&json!("pane.terminal.closed"), &json!("disconnected")),
        "{closed}"
    );
    assert!(orca.requests("terminal.subscribe").is_empty());
}

#[tokio::test]
async fn only_a_screen_the_user_opened_takes_the_size_back_from_the_computer() {
    let orca = orca_with_a_terminal().await;
    orca.take_back(PANE_KEY);
    let (_service, mut client) = app(&orca).await;

    open(&mut client, "reconnect").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY).1 == 1, "訂閱").await;
    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
    assert!(orca.requests("terminal.subscribe")[0]["params"]["intent"].is_null());

    close(&mut client, "reconnect").await;
    let opened = json!({"type": "pane.terminal.open", "request_id": "t", "target": PANE, "columns": 100, "rows": 50, "user_opened": true});
    client.send(opened).await;
    sized(&orca, (100, 50)).await;
}

#[tokio::test]
async fn rotating_after_the_computer_took_the_terminal_back_still_leaves_it_alone() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client, mut screen) = fitted(&orca).await;
    orca.take_back(PANE_KEY);
    resized(&mut client, &mut screen, (40, 6)).await;

    client.send(resize("t", 30, 10)).await;
    wait_until(|| !orca.requests("terminal.updateViewport").is_empty(), "送出新尺寸").await;
    close(&mut client, "t").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY).1 == 0, "放開訂閱").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.requests("terminal.setDisplayMode"), Vec::<Value>::new());
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn leaving_before_the_screen_arrives_does_not_touch_a_terminal_the_computer_holds() {
    let orca = orca_with_a_terminal().await;
    orca.take_back(PANE_KEY);
    let (service, mut client) = app(&orca).await;
    orca.hold_next_reply("terminal.subscribe");

    open(&mut client, "t").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY).1 == 1, "訂閱").await;
    close(&mut client, "t").await;
    wait_until(|| orca.terminal_viewers(PANE_KEY).1 == 0, "放開訂閱").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.requests("terminal.setDisplayMode"), Vec::<Value>::new());
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn a_refused_restore_does_not_later_undo_the_computer_taking_the_terminal_back() {
    let mut orca = orca_with_a_terminal().await;
    let (service, mut client, _screen) = fitted(&orca).await;
    orca.refuse_with("terminal.setDisplayMode", "runtime_error");
    close(&mut client, "t").await;
    wait_until(|| orca.requests("terminal.setDisplayMode").len() >= 2, "重試").await;
    // 主機收到第二次被拒的回覆、記完了,才斷線。
    wait_until(|| saved_record(&service).contains(r#""pinned":false"#), "記下被拒").await;
    orca.refuse(None);

    orca.stop().await;
    orca.take_back(PANE_KEY);
    let sent = orca.requests("terminal.setDisplayMode").len();
    orca.listen().await;
    wait_until(|| !saved_record(&service).contains(PANE_KEY), "刪掉紀錄").await;
    service.service.restore_terminals().await;

    assert_eq!(orca.requests("terminal.setDisplayMode").len(), sent);
    assert!(!saved_record(&service).contains(PANE_KEY));
}

#[tokio::test]
async fn taking_over_gets_the_size_back_while_another_phone_is_already_watching() {
    let orca = orca_with_a_terminal().await;
    let (service, mut first, mut screen) = fitted(&orca).await;
    let mut second = connect(&service, &service.device_token).await;
    orca.take_back(PANE_KEY);
    resized(&mut first, &mut screen, (40, 6)).await;

    let takeover = json!({"type": "pane.terminal.open", "request_id": "b", "target": PANE, "columns": 90, "rows": 30, "takeover": true});
    second.send(takeover).await;

    sized(&orca, (90, 30)).await;
    close(&mut second, "b").await;
    close(&mut first, "t").await;
    sized(&orca, (40, 6)).await;
}

#[tokio::test]
async fn scrolling_reaches_a_program_that_handles_it_in_the_way_it_asked() {
    let orca = orca_with_a_terminal().await;
    // alternate screen 加 SGR 滑鼠回報。
    orca.print(PANE_KEY, "\u{1b}[?1049h\u{1b}[?1000h\u{1b}[?1006hready");
    let (_service, mut client) = app(&orca).await;
    open(&mut client, "t").await;
    show_until(&mut client, &mut Screen::new(), "ready").await;

    client.send(scroll("t", "up", "wheel")).await;
    client.send(scroll("t", "down", "wheel")).await;
    client.send(scroll("t", "up", "page_key")).await;

    let wheel = "\u{1b}[<64;5;3M".repeat(3) + &"\u{1b}[<65;5;3M".repeat(3) + "\u{1b}[5~";
    wait_until(|| orca.typed(PANE_KEY) == wheel, "滾輪").await;
}

#[tokio::test]
async fn scrolling_an_alternate_screen_without_mouse_reporting_sends_arrow_keys() {
    let orca = orca_with_a_terminal().await;
    orca.print(PANE_KEY, "\u{1b}[?1049h\u{1b}[?1hready");
    let (_service, mut client) = app(&orca).await;
    open(&mut client, "t").await;
    show_until(&mut client, &mut Screen::new(), "ready").await;

    client.send(scroll("t", "up", "wheel")).await;
    client.send(scroll("t", "down", "page_key")).await;

    let keys = "\u{1b}OA".repeat(3) + "\u{1b}[6~";
    wait_until(|| orca.typed(PANE_KEY) == keys, "方向鍵").await;
}

#[tokio::test]
async fn an_ended_terminal_is_not_offered() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;

    orca.drop_terminal_handle(PANE_KEY);

    let agent = agent_until(&mut client, |agent| !offers(agent, "terminal")).await;
    for capability in ["send", "stop", "answer"] {
        assert!(!offers(&agent, capability), "{agent}");
    }
    assert_eq!(open(&mut client, "t").await["code"], "agent_action_unsupported");
}

#[tokio::test]
async fn opening_a_disconnected_terminal_says_it_is_over_without_asking_orca_to_wait() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    orca.disconnect_terminal(PANE_KEY);

    open(&mut client, "t").await;
    let closed = client.receive().await;

    assert_eq!((&closed["ending"], &closed["code"]), (&json!("closed"), &json!("not_found")), "{closed}");
    assert_eq!(orca.requests("terminal.subscribe"), Vec::<Value>::new());
}

#[tokio::test]
async fn a_read_only_device_watches_without_taking_the_right_to_type() {
    let orca = orca_with_a_terminal().await;
    orca.print(PANE_KEY, "hello");
    let (service, _writer) = app(&orca).await;
    let token = service.pair_device("借出的 iPad", true).device_token;
    let mut reader = connect(&service, &token).await;
    let mut screen = Screen::new();

    assert_eq!(open(&mut reader, "t").await["read_only"], true);
    show_until(&mut reader, &mut screen, "hello").await;
    let replay = reader.request(json!({"type": "pane.terminal.replay", "request_id": "r", "target": PANE})).await;
    assert_eq!(replay["type"], "pane.terminal.replay.chunk", "{replay}");
    assert_eq!(reader.receive().await["type"], "pane.terminal.replay.end");

    reader.send(input("t", "x")).await;
    assert_eq!(reader.receive().await["code"], "read_only_device");
    for message in [
        json!({"type": "pane.send_text", "request_id": "s", "pane_id": PANE, "text": "x"}),
        json!({"type": "pane.send_keys", "request_id": "s", "pane_id": PANE, "keys": ["enter"]}),
    ] {
        assert_eq!(reader.request(message).await["code"], "read_only_device");
    }
    assert_eq!(orca.terminal_viewers(PANE_KEY), (1, 0));
    assert!(
        orca.requests("terminal.subscribe")
            .iter()
            .all(|request| request["params"]["client"]["type"] == "desktop")
    );
    for message in [resize("t", 30, 10), scroll("t", "up", "wheel")] {
        assert_eq!(reader.request(message).await["code"], "read_only_device");
    }
    assert_eq!(orca.terminal_size(PANE_KEY), (40, 6));
    assert_eq!(orca.requests("terminal.updateViewport"), Vec::<Value>::new());
    assert_eq!(orca.requests("terminal.send"), Vec::<Value>::new());
}

#[tokio::test]
async fn an_app_that_does_not_know_agent_sources_cannot_reach_a_terminal() {
    let orca = orca_with_a_terminal().await;
    let (service, _client) = app(&orca).await;
    let mut old = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true});
    old.request(hello).await;

    for message in [
        json!({"type": "pane.terminal.open", "request_id": "t", "target": PANE, "columns": 80, "rows": 24}),
        json!({"type": "pane.terminal.replay", "request_id": "t", "target": PANE}),
        json!({"type": "pane.send_text", "request_id": "t", "pane_id": PANE, "text": "x"}),
        json!({"type": "pane.send_keys", "request_id": "t", "pane_id": PANE, "keys": ["enter"]}),
    ] {
        assert_eq!(old.request(message).await["code"], "agent_action_unsupported");
    }
    assert_eq!(orca.requests("terminal.subscribe"), Vec::<Value>::new());
}

async fn send_text(client: &mut TestClient, text: &str) -> Value {
    client
        .request(json!({"type": "pane.send_text", "request_id": "s", "pane_id": PANE, "text": text, "expected_session": SESSION}))
        .await
}

async fn send_keys(client: &mut TestClient, keys: Value) -> Value {
    client
        .request(json!({"type": "pane.send_keys", "request_id": "s", "pane_id": PANE, "keys": keys}))
        .await
}

#[tokio::test]
async fn text_and_named_keys_can_be_sent_without_opening_the_terminal() {
    let orca = orca_with_a_terminal().await;
    let (service, mut client) = app(&orca).await;

    assert_eq!(
        send_text(&mut client, "secret words").await,
        json!({"type": "pane.send_text.result", "request_id": "s", "outcome": "accepted"})
    );
    assert_eq!(orca.typed(PANE_KEY), "secret words");
    let keys = json!(["up", "enter", "esc", "ctrl+c", "shift+tab", "1", "alt+left"]);
    assert_eq!(
        send_keys(&mut client, keys).await,
        json!({"type": "pane.send_keys.result", "request_id": "s", "outcome": "accepted"})
    );
    let typed = "secret words\u{1b}[A\r\u{1b}\u{3}\u{1b}[Z1\u{1b}[1;3D";
    assert_eq!(orca.typed(PANE_KEY), typed);
    let unknown = send_keys(&mut client, json!(["enter", "warp"])).await;
    assert_eq!(unknown["code"], "agent_action_refused");
    assert_eq!(orca.typed(PANE_KEY), typed);

    orca.print(PANE_KEY, "\u{1b}[?1h");
    send_keys(&mut client, json!(["up"])).await;
    assert_eq!(orca.typed(PANE_KEY), format!("{typed}\u{1b}OA"));

    let audit = service.audit_log();
    assert!(audit.contains("pane.send_text") && audit.contains("pane.send_keys"), "{audit}");
    assert!(!audit.contains("secret words"), "{audit}");
    wait_until(|| orca.terminal_viewers(PANE_KEY) == (0, 0), "放開訂閱").await;
}

#[tokio::test]
async fn nothing_is_typed_into_another_conversation() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;

    orca.change_row(SESSION, json!({"orcaSessionId": "root-next"}));
    assert_eq!(send_text(&mut client, "y").await["code"], "pane_changed");
    let guarded = json!({"type": "pane.send_text", "request_id": "s", "pane_id": PANE, "text": "y", "expected_screen": "abc"});
    assert_eq!(client.request(guarded).await["code"], "invalid_message");

    orca.close_chat("root-next");
    assert_eq!(send_keys(&mut client, json!(["enter"])).await["code"], "pane_changed");
    assert_eq!(orca.typed(PANE_KEY), "");
}

#[tokio::test]
async fn a_delivery_that_cannot_be_proven_is_reported_as_such() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    let answered = |fields: Value| {
        let mut send = json!({"handle": "term_1", "accepted": false, "bytesWritten": 0});
        for (field, value) in fields.as_object().unwrap() {
            send[field] = value.clone();
        }
        Some(Answer::Result(json!({"send": send})))
    };

    let unverifiable = json!({"writeSettlement": {"outcome": "unverifiable", "reason": "settlement_timeout", "bytesHandedToTransport": true}});
    orca.answer_actions(answered(unverifiable));
    assert_eq!(send_text(&mut client, "a").await["outcome"], "unproven");
    orca.answer_actions(answered(json!({"writeSettlement": {"outcome": "refused", "reason": "transport_queue_full"}})));
    assert_eq!(send_text(&mut client, "a").await["code"], "agent_action_refused");
    orca.answer_actions(answered(json!({})));
    assert_eq!(send_text(&mut client, "a").await["code"], "agent_action_refused");
    orca.answer_actions(Some(Answer::Error(json!({"code": "terminal_not_writable", "message": ""}))));
    assert_eq!(send_text(&mut client, "a").await["code"], "pane_changed");
    orca.answer_actions(Some(Answer::Error(json!({"code": "runtime_error", "message": ""}))));
    assert_eq!(send_text(&mut client, "a").await["outcome"], "unproven");
    orca.answer_actions(Some(Answer::HangsUp));
    assert_eq!(send_text(&mut client, "a").await["outcome"], "unproven");
}

#[tokio::test]
async fn input_that_does_not_arrive_ends_the_stream_and_nothing_after_it_is_sent() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    orca.answer_actions(Some(Answer::Result(
        json!({"send": {"handle": "term_1", "accepted": false, "bytesWritten": 0}}),
    )));
    open(&mut client, "t").await;
    client.receive().await;

    client.send(input("t", "rm -rf ")).await;
    client.send(input("t", "build\r")).await;

    assert_eq!(
        client.receive().await,
        json!({"type": "pane.terminal.closed", "stream_id": "t", "ending": "closed", "code": "unknown", "reason": "input was not delivered"})
    );
    assert_eq!(orca.requests("terminal.send").len(), 1);

    orca.answer_actions(None);
    open(&mut client, "t2").await;
    client.receive().await;
    let invalid = json!({"type": "pane.terminal.input", "stream_id": "t2", "bytes": STANDARD.encode([b'a', 0xff])});
    client.send(invalid).await;
    assert_eq!(client.receive().await["reason"], "input is not valid UTF-8 text");
}

#[tokio::test]
async fn the_same_agent_is_reached_again_after_orca_restarts() {
    let mut orca = orca_with_a_terminal().await;
    orca.print(PANE_KEY, "before");
    let (_service, mut client) = app(&orca).await;
    let mut screen = Screen::new();
    open(&mut client, "t").await;
    show_until(&mut client, &mut screen, "before").await;

    orca.stop().await;
    assert_eq!(
        client.receive().await,
        json!({"type": "pane.terminal.closed", "stream_id": "t", "ending": "disconnected"})
    );
    agent_until(&mut client, |agent| agent["status"] == "unknown" && agent["capabilities"] == json!([])).await;
    assert_eq!(open(&mut client, "down").await["code"], "agent_source_unavailable");

    orca.renew_handle(PANE_KEY, "term_2");
    orca.listen().await;
    agent_until(&mut client, |agent| offers(agent, "terminal")).await;
    open(&mut client, "again").await;
    show_until(&mut client, &mut Screen::new(), "before").await;
    client.send(input("again", "y")).await;
    wait_until(|| orca.typed(PANE_KEY) == "y", "重啟後打的字").await;
    assert_eq!(orca.requests("terminal.send")[0]["params"]["terminal"], "term_2");
}

#[tokio::test]
async fn the_last_words_arrive_before_the_terminal_is_reported_ended() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    let mut screen = Screen::new();
    open(&mut client, "t").await;
    screen.apply(&client.receive().await);

    orca.print(PANE_KEY, "bye");
    orca.exit_terminal(PANE_KEY);

    show_until(&mut client, &mut screen, "bye").await;
    let closed = client.receive().await;
    assert_eq!((&closed["ending"], &closed["code"]), (&json!("closed"), &json!("exited")), "{closed}");
    open(&mut client, "gone").await;
    let closed = client.receive().await;
    assert_eq!((&closed["ending"], &closed["code"]), (&json!("closed"), &json!("not_found")), "{closed}");
}

#[tokio::test]
async fn a_stream_orca_dropped_can_be_opened_again_and_one_without_its_agent_is_over() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    open(&mut client, "t").await;
    client.receive().await;

    orca.end_subscriptions(PANE_KEY);
    assert_eq!(client.receive().await["ending"], "disconnected");
    open(&mut client, "t2").await;
    assert_eq!(client.receive().await["type"], "pane.terminal.frame");

    orca.close_chat(SESSION);
    let closed = client.receive_within(HANG_LIMIT).await;
    assert_eq!((&closed["ending"], &closed["code"]), (&json!("closed"), &json!("exited")), "{closed}");
    assert_eq!(open(&mut client, "t3").await["code"], "pane_changed");
}

#[tokio::test]
async fn two_apps_share_the_right_to_type_and_the_one_that_stays_keeps_it() {
    let orca = orca_with_a_terminal().await;
    let (service, mut first) = app(&orca).await;
    let mut second = connect(&service, &service.device_token).await;
    open(&mut first, "a").await;
    first.receive().await;
    orca.print(PANE_KEY, "shared");
    first.receive().await;
    open(&mut second, "b").await;
    show_until(&mut second, &mut Screen::new(), "shared").await;
    assert_eq!(orca.terminal_viewers(PANE_KEY), (1, 1));

    second.send(json!({"type": "pane.terminal.close", "stream_id": "b"})).await;
    send_text(&mut second, "2").await;
    first.send(input("a", "1")).await;

    wait_until(|| orca.typed(PANE_KEY) == "21", "留下的人打的字").await;
    assert_eq!(orca.requests("terminal.subscribe").len(), 1);
}

#[tokio::test]
async fn the_replay_restores_what_scrolled_off_the_screen() {
    let orca = orca_with_a_terminal().await;
    let lines: Vec<String> = (1..=20).map(|number| format!("line {number}")).collect();
    orca.print(PANE_KEY, &lines.join("\r\n"));
    let (_service, mut client) = app(&orca).await;

    let chunk = client.request(json!({"type": "pane.terminal.replay", "request_id": "r", "target": PANE})).await;
    let end = client.receive().await;

    assert_eq!(end["type"], "pane.terminal.replay.end", "{end}");
    assert_eq!((&end["width"], &end["height"], &end["history_lines"]), (&json!(40), &json!(6), &json!(14)));
    let bytes = STANDARD.decode(chunk["bytes"].as_str().unwrap()).unwrap();
    assert!(String::from_utf8(bytes).unwrap().contains("line 1\r\n"));
}

#[tokio::test]
async fn a_slow_app_skips_output_and_ends_on_the_current_screen() {
    let orca = orca_with_a_terminal().await;
    let (_service, mut client) = app(&orca).await;
    let mut screen = Screen::new();
    open(&mut client, "t").await;
    screen.apply(&client.receive().await);

    let flood = "x".repeat(39) + "\r\n";
    for chunk in vec![flood.repeat(25_000); 20] {
        orca.print(PANE_KEY, &chunk);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    orca.print(PANE_KEY, "\u{1b}[2J\u{1b}[Hthe end");
    tokio::time::sleep(Duration::from_secs(1)).await;

    let (mut received, mut resyncs) = (0, 0);
    while screen.text()[0] != "the end" {
        let frame = client.receive_within(HANG_LIMIT).await;
        assert_ne!(frame["type"], "pane.terminal.closed", "{frame}");
        received += frame["bytes"].as_str().unwrap().len();
        resyncs += usize::from(frame["full"] == true);
        screen.apply(&frame);
    }

    assert!(screen.text()[1..].iter().all(String::is_empty), "{:?}", screen.text());
    assert!(resyncs > 0, "沒有補送完整畫面");
    assert!(received < 20 * 25_000 * 41, "送了 {received}");
}

#[tokio::test]
async fn an_app_that_knows_agent_sources_is_told_their_terminals_take_its_size() {
    let orca = orca_with_a_terminal().await;
    let (service, _client) = app(&orca).await;
    let mut client = TestClient::connect_with_token(&service, Some(&service.device_token)).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true, "accepts_herdr_state": true});

    let welcome = client.request(hello).await;

    assert!(
        welcome["features"]
            .as_array()
            .is_some_and(|features| features.contains(&json!("agent_terminal_fit"))),
        "{welcome}"
    );
}

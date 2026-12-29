//! Antigravity 的提問(raychiutw/purrdr.host#152、purrdr.ios#ADR-0020 2026-12-02):題目讀對話紀錄、回答由主機兩段送鍵並核對畫面，
//! 結果以對話紀錄為準。協定與 Claude 的提問(#151)相同，來源與送出方式不同。
//!
//! 畫面與對話紀錄的形狀是**手寫的**(Antigravity CLI 1.5.21，依 raychiutw/purrdr.host#126 留言描述)，不是真 TUI 錄製;
//! 提問框的版面(`Question n/m: 題目`、`> 1. [x] 選項` 的游標與勾選記號)需要在真 Antigravity 上驗證。

use crate::support;
use crate::support::HANG_LIMIT;

use std::path::{Path, PathBuf};
use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_antigravity_question_service};
use tempfile::TempDir;

const SESSION: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";
const PANE: &str = "w1:pB";
const FRUIT: &str = "Which fruits?";
const DRINK: &str = "Which drink?";

struct Fixture {
    home: TempDir,
    herdr: FakeHerdr,
    service: TestHostService,
}

fn options() -> ObserverOptions {
    ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        ..ObserverOptions::default()
    }
}

/// w1:pB 是 Antigravity(`agy`)，session 是 `SESSION`。
fn antigravity_snapshot(session: &str, status: &str) -> Value {
    let mut snapshot = recorded("session.snapshot.ndjson");
    let agent = snapshot["result"]["snapshot"]["agents"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|agent| agent["pane_id"] == PANE)
        .unwrap();
    agent["agent"] = json!("agy");
    agent["agent_status"] = json!(status);
    agent["agent_session"] = json!({"source": "herdr:agy", "agent": "agy", "kind": "id", "value": session});
    snapshot
}

impl Fixture {
    async fn start() -> Fixture {
        Fixture::start_with(Duration::from_secs(10), Duration::ZERO).await
    }

    async fn start_with(confirmation_wait: Duration, screen_delay: Duration) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start_delayed(vec![
            ("ping", recorded("ping.ndjson"), Duration::ZERO),
            ("session.snapshot", antigravity_snapshot(SESSION, "blocked"), Duration::ZERO),
            ("events.subscribe", recorded("events.subscribe.started.ndjson"), Duration::ZERO),
            ("pane.send_keys", json!({"result": {"type": "ok"}}), Duration::ZERO),
            ("pane.send_text", json!({"result": {"type": "ok"}}), Duration::ZERO),
            (
                "pane.read",
                json!({"result": {"type": "pane_read", "read": {"text": "", "truncated": false}}}),
                screen_delay,
            ),
        ])
        .await;
        let service = start_antigravity_question_service(herdr.socket.clone(), home.path().to_owned(), options(), confirmation_wait).await;
        herdr
            .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().any(|method| method == "session.snapshot"))
            .await;
        service.observer_subscribed().await;
        Fixture { home, herdr, service }
    }

    fn transcript_path(&self) -> PathBuf {
        [".gemini", "antigravity-cli", "brain", SESSION, ".system_generated", "logs", "transcript.jsonl"]
            .iter()
            .fold(self.home.path().to_owned(), |path, component| path.join(component))
    }

    fn append(&self, line: &Value) {
        append_line(&self.transcript_path(), line);
    }

    fn report(&self, status: &str) {
        self.herdr
            .push_event(json!({"event": "pane.agent_status_changed", "data": {"agent": "agy", "agent_status": status, "pane_id": PANE, "workspace_id": "w1"}}));
    }

    async fn device(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        let reply = client
            .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "requests-1", "kinds": ["question"]}))
            .await;
        assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
        client
    }

    /// 對話紀錄裡有一個沒回答的 `ask_question`，pane 變成 blocked，等裝置收到請求。
    async fn asked(&self, device: &mut TestClient, questions: &Value) -> String {
        self.append(&user_input(13));
        self.append(&ask_step(15, questions));
        self.report("blocked");
        let opened = next_message_of_type(device, "agent_request.opened").await;
        opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned()
    }

    fn send_calls(&self) -> Vec<Value> {
        self.herdr
            .requests()
            .into_iter()
            .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
            .map(|request| {
                let params = &request["params"];
                match request["method"].as_str() {
                    Some("pane.send_keys") => json!({"keys": params["keys"]}),
                    _ => json!({"text": params["text"]}),
                }
            })
            .collect()
    }

    /// 等第 `count` 批送鍵出去後，扮演 Antigravity 寫結果。
    fn write_result_after(&self, count: usize, step: Value) {
        let herdr_requests = self.herdr_handle();
        let path = self.transcript_path();
        tokio::spawn(async move {
            while herdr_requests.send_count() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            append_line(&path, &step);
        });
    }

    /// 等假 herdr 收到第 `count` 批送鍵(閘門擋住時，請求已記下、回應還沒回)。
    async fn wait_for_send(&self, count: usize) {
        let herdr_requests = self.herdr_handle();
        self.herdr.wait_until(|_| herdr_requests.send_count() >= count).await;
    }

    /// 對 `pane_id` 回報狀態並等到主機服務處理完它:事件依序處理，所以後面再送一個
    /// 「別的 Antigravity pane 變 blocked」(會去讀一次 session.snapshot 找提問)，等到那次讀取出現，前一個事件就必定處理完了。
    async fn report_and_settle(&self, status: &str) {
        let snapshots = || self.herdr.methods().iter().filter(|method| *method == "session.snapshot").count();
        let before = snapshots();
        self.report(status);
        self.herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": "agy", "agent_status": "blocked", "pane_id": "w9:p9", "workspace_id": "w9"}}),
        );
        self.herdr.wait_until(|_| snapshots() > before).await;
    }

    fn herdr_handle(&self) -> SendCounter {
        SendCounter {
            socket: self.herdr.requests_source(),
        }
    }
}

struct SendCounter {
    socket: Box<dyn Fn() -> Vec<Value> + Send + Sync>,
}

impl SendCounter {
    fn send_count(&self) -> usize {
        (self.socket)()
            .iter()
            .filter(|request| matches!(request["method"].as_str(), Some("pane.send_keys" | "pane.send_text")))
            .count()
    }
}

fn append_line(path: &Path, line: &Value) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}

async fn next_message_of_type(client: &mut TestClient, wanted: &str) -> Value {
    loop {
        let message = client.receive_within(HANG_LIMIT).await;
        if message["type"] == wanted {
            return message;
        }
    }
}

async fn reply_to(client: &mut TestClient, request_id: &str, message: Value) -> Value {
    client.send(message).await;
    reply_to_request(client, request_id).await
}

async fn reply_to_request(client: &mut TestClient, request_id: &str) -> Value {
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["request_id"] == request_id {
            return reply;
        }
    }
}

async fn answer(client: &mut TestClient, agent_request_id: &str, answers: Value) -> Value {
    reply_to(
        client,
        "q1",
        json!({"type": "question.answer", "request_id": "q1", "agent_request_id": agent_request_id, "action": "answer", "answers": answers}),
    )
    .await
}

// MARK: - 手寫的對話紀錄與畫面

fn user_input(step_index: i64) -> Value {
    json!({"step_index": step_index, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE", "created_at": "2026-12-02T08:00:00Z",
        "content": "<USER_REQUEST>\nAsk me some questions.\n</USER_REQUEST>"})
}

/// `PLANNER_RESPONSE` 帶一個 `ask_question`:`args.questions` 是 JSON 文字(與 agent-transcript-cases.json 的真實紀錄相同)。
fn ask_step(step_index: i64, questions: &Value) -> Value {
    json!({"step_index": step_index, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T08:00:01Z",
        "model": "gemini-4-neon-low", "tool_calls": [{"name": "ask_question", "args": {"questions": questions.to_string()}}]})
}

/// 結果 step(`GENERIC`):`A<n>: <答案>` 一題一行;略過的題目答案是 `User Skipped`(`A1: User Skipped`)。
fn result_step(step_index: i64, body: &str) -> Value {
    json!({"step_index": step_index, "source": "MODEL", "type": "GENERIC", "status": "DONE", "created_at": "2026-12-02T08:00:09Z",
        "content": format!("Created At: 2026-12-02T16:00:01+08:00\nCompleted At: 2026-12-02T16:00:09+08:00\n{body}")})
}

fn fruit_and_drink() -> Value {
    json!([
        {"is_multi_select": true, "options": ["Apple", "Banana", "Cherry"], "question": FRUIT},
        {"is_multi_select": false, "options": ["Tea", "Coffee"], "question": DRINK},
    ])
}

fn one_drink() -> Value {
    json!([{"is_multi_select": false, "options": ["Tea", "Coffee", "Water"], "question": DRINK}])
}

fn one_fruit() -> Value {
    json!([{"is_multi_select": true, "options": ["Apple", "Banana", "Cherry"], "question": FRUIT}])
}

/// 提問框畫面:前面是對話裡的題目回顯(不能拿它當提問框)。
#[allow(clippy::too_many_arguments)]
fn question_box(index: usize, total: usize, question: &str, labels: &[&str], checked: &[usize], cursor: usize, multi: bool, input: &str) -> String {
    let mut screen = format!("▸ Use ask_question to ask me: {question}\n\n Question {index}/{total}: {question}\n\n");
    for (position, label) in labels.iter().enumerate() {
        let number = position + 1;
        let marker = if cursor == number { ">" } else { " " };
        let check = if multi { if checked.contains(&number) { "[x] " } else { "[ ] " } } else { "" };
        screen.push_str(&format!(" {marker} {number}. {check}{label}\n"));
    }
    let write_in = labels.len() + 1;
    let marker = if cursor == write_in { ">" } else { " " };
    screen.push_str(&format!(" {marker} {write_in}. Write-in...\n"));
    if !input.is_empty() {
        screen.push_str(&format!("\n  Your answer:\n  {input}\n\n\n  enter Submit · esc Back\n"));
    }
    screen
}

fn fruit_box(index: usize, total: usize, checked: &[usize], input: &str) -> String {
    question_box(index, total, FRUIT, &["Apple", "Banana", "Cherry"], checked, 1, true, input)
}

fn drink_box(index: usize, total: usize, cursor: usize) -> String {
    question_box(index, total, DRINK, &["Tea", "Coffee"], &[], cursor, false, "")
}

fn keys(names: &[&str]) -> Value {
    json!({"keys": names})
}

// MARK: - 發現提問

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_antigravity_pane_with_an_unanswered_ask_question_reaches_the_device() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;

    fixture.append(&user_input(13));
    fixture.append(&ask_step(15, &fruit_and_drink()));
    fixture.report("blocked");

    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let request = &opened["agent_request"];
    assert_eq!(request["kind"], "question");
    assert_eq!(request["pane_id"], PANE);
    assert_eq!(request["session_id"], SESSION);
    let questions = request["question"]["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["question"], FRUIT);
    assert_eq!(questions[0]["multi_select"], true);
    assert_eq!(
        questions[0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["label"].clone())
            .collect::<Vec<_>>(),
        ["Apple", "Banana", "Cherry"]
    );
    assert_eq!(questions[1]["multi_select"], false);
    assert_eq!(request["question"]["discuss_available"], false, "Antigravity 沒有「先討論」");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_pane_without_an_unanswered_ask_question_opens_nothing() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;

    // 權限提示:最後一個 step 是別的工具呼叫，不是提問。
    fixture.append(&user_input(13));
    fixture.append(
        &json!({"step_index": 15, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T08:00:01Z",
        "tool_calls": [{"name": "run_command", "args": {"CommandLine": "rm -rf build"}}]}),
    );
    // 等主機服務處理完這個事件(不靠 sleep 猜):之後才斷言「什麼都沒開」才有意義。
    fixture.report_and_settle("blocked").await;

    let reply = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s2", "stream_id": "requests-2", "kinds": ["question"]}))
        .await;
    assert_eq!(reply["pending"], json!([]), "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_was_already_answered_in_the_transcript_opens_nothing() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;

    fixture.append(&ask_step(15, &one_drink()));
    fixture.append(&result_step(16, "A1: Tea"));
    // 等主機服務處理完這個事件(不靠 sleep 猜):之後才斷言「什麼都沒開」才有意義。
    fixture.report_and_settle("blocked").await;

    let reply = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s2", "stream_id": "requests-2", "kinds": ["question"]}))
        .await;
    assert_eq!(reply["pending"], json!([]), "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_with_more_than_nine_options_is_shown_but_can_only_be_answered_on_the_terminal() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let twelve: Vec<String> = (1..=12).map(|number| format!("Option {number}")).collect();

    let id = fixture
        .asked(&mut device, &json!([{"is_multi_select": false, "options": twelve, "question": "Pick one?"}]))
        .await;

    let reply = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s2", "stream_id": "requests-2", "kinds": ["question"]}))
        .await;
    let request = &reply["pending"][0];
    assert_eq!(request["question"]["terminal_only"], true, "沒驗過的形狀只發「到終端機回答」:{reply}");
    assert_eq!(request["question"]["questions"][0]["question"], "Pick one?", "題目照常帶，手機看得到在問什麼");
    assert_eq!(request["question"]["questions"][0]["options"].as_array().unwrap().len(), 12);
    let rejected = answer(&mut device, &id, json!([{"selected": ["Option 1"]}])).await;
    assert_eq!(rejected["code"], "agent_request_terminal_only", "{rejected}");
    assert_eq!(fixture.send_calls(), Vec::<Value>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supported_question_does_not_claim_to_be_terminal_only() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    fixture.append(&user_input(13));
    fixture.append(&ask_step(15, &one_drink()));
    fixture.report("blocked");

    let opened = next_message_of_type(&mut device, "agent_request.opened").await;

    assert!(opened["agent_request"]["question"].get("terminal_only").is_none(), "{opened}");
}

#[tokio::test(flavor = "multi_thread")]
async fn answering_on_the_terminal_closes_the_request() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;

    fixture.append(&result_step(16, "A1: Coffee"));

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], id);
    assert_eq!(closed["outcome"], "answered_on_terminal");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_request_is_gone_when_the_pane_stops_waiting_without_a_result() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;

    fixture.report("idle");

    let closed = next_message_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], id);
    assert_eq!(closed["outcome"], "gone");
}

// MARK: - 兩段送鍵

#[tokio::test(flavor = "multi_thread")]
async fn two_questions_are_typed_per_question_and_the_final_enter_comes_last_after_checking_the_screen() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &fruit_and_drink()).await;
    fixture.herdr.script_screens(vec![
        fruit_box(1, 2, &[], ""),
        fruit_box(1, 2, &[1, 3], ""),
        drink_box(2, 2, 1),
        drink_box(2, 2, 2),
        drink_box(2, 2, 2),
    ]);
    fixture.write_result_after(4, result_step(16, "A1: Apple, Cherry\nA2: Coffee"));

    let result = answer(&mut device, &id, json!([{"selected": ["Apple", "Cherry"]}, {"selected": ["Coffee"]}])).await;

    assert_eq!(result["type"], "question.answer.result", "{result}");
    assert_eq!(result["outcome"], "adopted");
    assert_eq!(
        fixture.send_calls(),
        [keys(&["1", "3"]), keys(&["enter"]), keys(&["down"]), keys(&["enter"])],
        "最後一題單選不送數字鍵(數字鍵本身會送出)，用方向鍵選定、核對後才送 Enter"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_question_single_select_never_sends_a_digit_and_enter_is_the_last_key() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    let drink = |cursor| question_box(1, 1, DRINK, &["Tea", "Coffee", "Water"], &[], cursor, false, "");
    fixture.herdr.script_screens(vec![drink(1), drink(3), drink(3)]);
    fixture.write_result_after(2, result_step(16, "A1: Water"));

    let result = answer(&mut device, &id, json!([{"selected": ["Water"]}])).await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    assert_eq!(fixture.send_calls(), [keys(&["down", "down"]), keys(&["enter"])]);
}

#[tokio::test(flavor = "multi_thread")]
async fn choosing_the_first_option_of_a_single_question_only_sends_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    let drink = |cursor| question_box(1, 1, DRINK, &["Tea", "Coffee", "Water"], &[], cursor, false, "");
    fixture.herdr.script_screens(vec![drink(1), drink(1)]);
    fixture.write_result_after(1, result_step(16, "A1: Tea"));

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    assert_eq!(fixture.send_calls(), [keys(&["enter"])]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_text_goes_in_through_the_write_in_option_before_the_final_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    fixture.herdr.script_screens(vec![
        fruit_box(1, 1, &[], ""),
        fruit_box(1, 1, &[1], ""),
        fruit_box(1, 1, &[1], "dragon fruit 火龍果"),
        fruit_box(1, 1, &[1], "dragon fruit 火龍果"),
    ]);
    fixture.write_result_after(3, result_step(16, "A1: Apple, dragon fruit 火龍果"));

    let result = answer(&mut device, &id, json!([{"selected": ["Apple"], "text": "dragon fruit 火龍果"}])).await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    assert_eq!(
        fixture.send_calls(),
        [keys(&["1", "4"]), json!({"text": "dragon fruit 火龍果"}), keys(&["enter"])],
        "Write-in 是最後一個選項的序號"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narrow_screen_that_wraps_the_question_still_matches() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    let wrap = |screen: String| screen.replace(&format!("Question 1/1: {FRUIT}"), "Question 1/1: Which\n fruits?");
    fixture.herdr.script_screens(vec![
        wrap(fruit_box(1, 1, &[], "")),
        wrap(fruit_box(1, 1, &[2], "")),
        wrap(fruit_box(1, 1, &[2], "")),
    ]);
    fixture.write_result_after(2, result_step(16, "A1: Banana"));

    let result = answer(&mut device, &id, json!([{"selected": ["Banana"]}])).await;

    assert_eq!(result["outcome"], "adopted", "{result}");
}

// MARK: - 對不上就停手

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_that_is_not_the_question_box_sends_nothing() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    // 只有對話裡的題目回顯，提問框還沒畫出來。
    fixture
        .herdr
        .script_screens(vec![format!("▸ Use ask_question to ask me: {DRINK}\n\n(thinking...)\n")]);

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert!(result.get("leftover_input").is_none(), "還沒送任何鍵:{result}");
    assert_eq!(fixture.send_calls(), Vec::<Value>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_asking_a_different_question_sends_nothing() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &fruit_and_drink()).await;
    fixture.herdr.script_screens(vec![question_box(
        1,
        2,
        "Another question entirely?",
        &["Apple", "Banana", "Cherry"],
        &[],
        1,
        true,
        "",
    )]);

    let result = answer(&mut device, &id, json!([{"selected": ["Apple"]}, {"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(fixture.send_calls(), Vec::<Value>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn options_that_someone_already_ticked_stop_before_sending() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    fixture.herdr.script_screens(vec![fruit_box(1, 1, &[1], "")]);

    let result = answer(&mut device, &id, json!([{"selected": ["Cherry"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(fixture.send_calls(), Vec::<Value>::new(), "已被勾過 Apple，再送 1 3 會把勾選反過來");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_that_no_longer_matches_after_the_selection_stops_without_enter_and_reports_leftover_keys() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &fruit_and_drink()).await;
    // 送出選擇鍵後，題目已被人在電腦上答掉:畫面回到下一題。
    fixture.herdr.script_screens(vec![fruit_box(1, 2, &[], ""), drink_box(2, 2, 1)]);

    let result = answer(&mut device, &id, json!([{"selected": ["Apple", "Cherry"]}, {"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(result["leftover_input"], true, "沒有 Enter 的殘鍵留在輸入框，請使用者到終端機確認:{result}");
    assert_eq!(fixture.send_calls(), [keys(&["1", "3"])], "不重送、不送 Enter");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_answer_closes_the_request_as_unconfirmed_and_never_as_answered() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let mut observer = fixture.device().await;
    let id = fixture.asked(&mut device, &fruit_and_drink()).await;
    fixture.herdr.script_screens(vec![fruit_box(1, 2, &[], ""), drink_box(2, 2, 1)]);

    let result = answer(&mut device, &id, json!([{"selected": ["Apple", "Cherry"]}, {"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    let closed = next_message_of_type(&mut observer, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], id);
    assert_eq!(closed["outcome"], "unconfirmed", "停手時不能對其他裝置謊報已回答:{closed}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_never_reached_herdr_says_so_and_the_request_keeps_waiting() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.stop_listening();

    let failed = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;
    assert_eq!(
        (&failed["code"], &failed["may_have_reached_herdr"]),
        (&json!("herdr_error"), &json!(false)),
        "{failed}"
    );

    fixture.herdr.listen_again();
    fixture.herdr.script_screens(vec![drink_box(2, 2, 1)]);
    let stopped = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;
    assert_eq!(stopped["outcome"], "unconfirmed", "請求還在等,第二次才因為畫面對不上停手:{stopped}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn herdr_that_stops_before_the_first_key_leaves_the_request_waiting() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(2, 2, 1)]);
    let reads = fixture.herdr.count("pane.read");
    let reading = fixture.herdr.hold_next("pane.read");
    device
        .send(json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "answer", "answers": [{"selected": ["Tea"]}]}))
        .await;
    fixture.herdr.wait_until(|herdr| herdr.count("pane.read") > reads).await;
    fixture.herdr.stop_listening();
    reading.release();

    let failed = reply_to_request(&mut device, "q1").await;
    assert_eq!(
        (&failed["code"], &failed["may_have_reached_herdr"]),
        (&json!("herdr_error"), &json!(false)),
        "{failed}"
    );

    fixture.herdr.listen_again();
    let stopped = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;
    assert_eq!(stopped["outcome"], "unconfirmed", "請求還在等:{stopped}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fully_typed_answer_closes_the_request_as_answered_only_after_the_keys_were_sent() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let mut observer = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);
    fixture.write_result_after(1, result_step(16, "A1: Tea"));

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    let closed = next_message_of_type(&mut observer, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered", "{closed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pane_leaving_blocked_while_keys_are_typed_does_not_close_the_request_as_gone() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let mut observer = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);
    fixture.write_result_after(1, result_step(16, "A1: Tea"));
    // 送鍵卡在假 herdr:鍵已送出、回應還沒回，pane 在這時離開 blocked。
    let typing = fixture.herdr.hold_next("pane.send_keys");
    device
        .send(json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "answer", "answers": [{"selected": ["Tea"]}]}))
        .await;
    fixture.wait_for_send(1).await;

    fixture.report_and_settle("idle").await;
    typing.release();

    let closed = next_message_of_type(&mut observer, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered", "送鍵期間離開 blocked 要等送完才結束，結果才是真的:{closed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_answer_while_the_keys_are_still_being_typed_is_rejected() {
    let fixture = Fixture::start().await;
    let mut first = fixture.device().await;
    let mut second = fixture.device().await;
    let id = fixture.asked(&mut first, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);
    fixture.write_result_after(1, result_step(16, "A1: Tea"));
    let typing = fixture.herdr.hold_next("pane.send_keys");
    first
        .send(json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "answer", "answers": [{"selected": ["Tea"]}]}))
        .await;
    fixture.wait_for_send(1).await;

    let late = reply_to(
        &mut second,
        "q9",
        json!({"type": "question.answer", "request_id": "q9", "agent_request_id": id, "action": "answer", "answers": [{"selected": ["Tea"]}]}),
    )
    .await;

    assert_eq!(late["type"], "error", "{late}");
    typing.release();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_device_cannot_answer_an_antigravity_question() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    let read_only = fixture.service.pair_device("唯讀裝置", true);
    let mut watcher = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    watcher
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    let rejected = answer(&mut watcher, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(rejected["code"], "read_only_device", "{rejected}");
    assert!(fixture.send_calls().is_empty());
    let reply = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s2", "stream_id": "requests-2", "kinds": ["question"]}))
        .await;
    assert_eq!(reply["pending"][0]["agent_request_id"], json!(id), "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_agent_session_changed_nothing_is_sent() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1)]);
    fixture
        .herdr
        .set_reply("session.snapshot", antigravity_snapshot("11111111-1111-1111-1111-111111111111", "blocked"));

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(fixture.send_calls(), Vec::<Value>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_result_in_the_transcript_the_outcome_is_unconfirmed_and_nothing_is_resent() {
    let fixture = Fixture::start_with(Duration::from_millis(400), Duration::ZERO).await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert!(result.get("leftover_input").is_none(), "Enter 已送出，不是殘字:{result}");
    assert_eq!(fixture.send_calls(), [keys(&["enter"])]);
}

// MARK: - 結果以對話紀錄為準

#[tokio::test(flavor = "multi_thread")]
async fn a_different_answer_in_the_transcript_is_reported_as_answered_elsewhere() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);
    fixture.write_result_after(1, result_step(16, "A1: Coffee"));

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "answered_elsewhere", "{result}");
    assert_eq!(result["actual_answers"], json!([{"question": DRINK, "answer": "Coffee"}]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skipped_result_after_sending_an_answer_means_the_question_was_gone() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);
    fixture.write_result_after(1, result_step(16, "A1: User Skipped"));

    let result = answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await;

    assert_eq!(result["outcome"], "gone", "{result}");
}

#[tokio::test(flavor = "multi_thread")]
async fn skipping_sends_escape_and_is_adopted_when_the_transcript_says_user_skipped() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &fruit_and_drink()).await;
    fixture.herdr.script_screens(vec![fruit_box(1, 2, &[], ""), fruit_box(1, 2, &[], "")]);
    fixture.write_result_after(1, result_step(16, "A1: User Skipped"));

    let result = reply_to(
        &mut device,
        "q2",
        json!({"type": "question.answer", "request_id": "q2", "agent_request_id": id, "action": "cancel", "answers": []}),
    )
    .await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    assert_eq!(fixture.send_calls(), [keys(&["esc"])]);
}

// MARK: - 回答不合格

#[tokio::test(flavor = "multi_thread")]
async fn discussing_first_is_not_available_for_antigravity_and_the_request_keeps_waiting() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;

    let rejected = reply_to(
        &mut device,
        "q3",
        json!({"type": "question.answer", "request_id": "q3", "agent_request_id": id, "action": "discuss", "answers": []}),
    )
    .await;

    assert_eq!(rejected["type"], "error", "{rejected}");
    assert_eq!(rejected["code"], "invalid_message");
    fixture.herdr.script_screens(vec![drink_box(1, 1, 1), drink_box(1, 1, 1)]);
    fixture.write_result_after(1, result_step(16, "A1: Tea"));
    assert_eq!(answer(&mut device, &id, json!([{"selected": ["Tea"]}])).await["outcome"], "adopted");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_with_a_missing_question_or_text_for_a_nine_option_question_is_rejected() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let nine: Vec<String> = (1..=9).map(|number| format!("Option {number}")).collect();
    let id = fixture
        .asked(
            &mut device,
            &json!([{"is_multi_select": false, "options": nine, "question": "Pick?"}, {"is_multi_select": false, "options": ["Yes", "No"], "question": "Sure?"}]),
        )
        .await;

    let missing = answer(&mut device, &id, json!([{"selected": ["Option 1"]}])).await;
    assert_eq!(missing["code"], "invalid_message", "{missing}");
    let unreachable_write_in = answer(&mut device, &id, json!([{"text": "mine"}, {"selected": ["Yes"]}])).await;
    assert_eq!(
        unreachable_write_in["code"], "invalid_message",
        "九個選項時 Write-in 是第 10 個，數字鍵送不出去:{unreachable_write_in}"
    );
    assert_eq!(fixture.send_calls(), Vec::<Value>::new());
}

// MARK: - Pane 寫入鎖

#[tokio::test(flavor = "multi_thread")]
async fn other_writes_to_the_pane_wait_until_the_whole_answer_is_done() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &fruit_and_drink()).await;
    fixture.herdr.script_screens(vec![
        fruit_box(1, 2, &[], ""),
        fruit_box(1, 2, &[1, 3], ""),
        drink_box(2, 2, 1),
        drink_box(2, 2, 2),
        drink_box(2, 2, 2),
    ]);
    fixture.write_result_after(4, result_step(16, "A1: Apple, Cherry\nA2: Coffee"));
    let mut other = TestClient::connect(&fixture.service).await;
    other
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    let typing = fixture.herdr.hold_next("pane.send_keys");
    device
        .send(
            json!({"type": "question.answer", "request_id": "q1", "agent_request_id": id, "action": "answer",
            "answers": [{"selected": ["Apple", "Cherry"]}, {"selected": ["Coffee"]}]}),
        )
        .await;
    fixture.wait_for_send(1).await;
    // 第一批送鍵卡住時，別的裝置也要寫同一個 pane:它得排在整串之後。
    other
        .send(json!({"type": "pane.send_keys", "request_id": "x1", "pane_id": PANE, "keys": ["x"]}))
        .await;
    typing.release();
    let intruder = loop {
        let message = other.receive_within(HANG_LIMIT).await;
        if message["request_id"] == "x1" {
            break message;
        }
    };
    assert_eq!(intruder["type"], "pane.send_keys.result", "{intruder}");

    let calls = fixture.send_calls();
    assert_eq!(calls.last().unwrap(), &keys(&["x"]), "別人的寫入排在整串之後:{calls:?}");
    assert_eq!(&calls[..4], [keys(&["1", "3"]), keys(&["enter"]), keys(&["down"]), keys(&["enter"])]);
}

// MARK: - 核對選擇結果(mutation 後補)

#[tokio::test(flavor = "multi_thread")]
async fn ticks_in_a_different_order_than_the_transcript_lists_them_are_still_adopted() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    fixture
        .herdr
        .script_screens(vec![fruit_box(1, 1, &[], ""), fruit_box(1, 1, &[1, 3], ""), fruit_box(1, 1, &[1, 3], "")]);
    fixture.write_result_after(2, result_step(16, "A1: Apple, Cherry"));

    let result = answer(&mut device, &id, json!([{"selected": ["Cherry", "Apple"]}])).await;

    assert_eq!(result["outcome"], "adopted", "多選答案依選項順序列出，與送出順序無關:{result}");
}

#[tokio::test(flavor = "multi_thread")]
async fn other_options_ticked_than_asked_for_stop_before_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    fixture.herdr.script_screens(vec![fruit_box(1, 1, &[], ""), fruit_box(1, 1, &[1, 2], "")]);

    let result = answer(&mut device, &id, json!([{"selected": ["Apple", "Cherry"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(result["leftover_input"], true);
    assert_eq!(fixture.send_calls(), [keys(&["1", "3"])], "勾的不是要的選項，不送 Enter");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_on_the_wrong_option_stops_before_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_drink()).await;
    let drink = |cursor| question_box(1, 1, DRINK, &["Tea", "Coffee", "Water"], &[], cursor, false, "");
    fixture.herdr.script_screens(vec![drink(1), drink(2)]);

    let result = answer(&mut device, &id, json!([{"selected": ["Water"]}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(fixture.send_calls(), [keys(&["down", "down"])], "游標停在 Coffee，不送 Enter");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_text_that_never_shows_up_on_screen_stops_before_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    fixture
        .herdr
        .script_screens(vec![fruit_box(1, 1, &[], ""), fruit_box(1, 1, &[1], ""), fruit_box(1, 1, &[1], "")]);

    let result = answer(&mut device, &id, json!([{"selected": ["Apple"], "text": "dragon fruit"}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(result["leftover_input"], true);
    assert_eq!(
        fixture.send_calls(),
        [keys(&["1", "4"]), json!({"text": "dragon fruit"})],
        "文字沒出現在畫面上，不送 Enter"
    );
}

// MARK: - 真 TUI 錄製(Antigravity CLI 1.5.21,fixtures/antigravity-1.5.21/)

fn capture_path(file: &str) -> PathBuf {
    support::package_directory().join("../../fixtures/antigravity-1.5.21").join(file)
}

/// 錄製檔裡的畫面:(標題, 畫面文字),依出現順序。
fn recorded_screens(file: &str) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(capture_path(file)).unwrap();
    let mut screens = Vec::new();
    let mut current: Option<(String, Vec<&str>)> = None;
    for line in text.lines() {
        if let Some(header) = line.strip_prefix("===== SCREEN: ") {
            let label = header.split(" (").next().unwrap().trim_end_matches(" =====").to_owned();
            current = Some((label, Vec::new()));
        } else if line == "===== END =====" {
            if let Some((label, lines)) = current.take() {
                screens.push((label, lines.join("\n")));
            }
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    screens
}

/// 錄製檔裡標題是 `label` 的第 `nth` 張畫面(從 0 起)。
fn recorded_screen(file: &str, label: &str, nth: usize) -> String {
    recorded_screens(file)
        .into_iter()
        .filter(|(candidate, _)| candidate == label)
        .nth(nth)
        .unwrap_or_else(|| panic!("{file} 沒有第 {nth} 張「{label}」"))
        .1
}

/// 錄製的對話紀錄 step(`agy-transcript.jsonl` 或各檔裡的 TRANSCRIPT 段)。
fn recorded_step(file: &str, step_index: i64) -> Value {
    let text = std::fs::read_to_string(capture_path(file)).unwrap();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|step| step["step_index"] == step_index)
        .unwrap_or_else(|| panic!("{file} 沒有 step {step_index}"))
}

const THREE: &str = "agy-c-three-mixed-write-in.txt";

fn three_question_screens() -> Vec<String> {
    vec![
        recorded_screen(THREE, "before Q1 toggle 1", 0),
        recorded_screen(THREE, "after Q1 write-in 4 again", 0),
        recorded_screen(THREE, "after Q1 type text", 1),
        recorded_screen(THREE, "after Q1 submit", 1),
        recorded_screen(THREE, "after Q2 write-in 3", 0),
        recorded_screen(THREE, "after Q2 type text", 0),
        recorded_screen(THREE, "after Q2 submit", 0),
        recorded_screen(THREE, "after Q3 down", 0),
        recorded_screen(THREE, "after Q3 submit all", 0),
    ]
}

async fn asked_with_recorded(fixture: &Fixture, device: &mut TestClient, file: &str, user_step: i64, call_step: i64) -> String {
    fixture.append(&recorded_step(file, user_step));
    fixture.append(&recorded_step(file, call_step));
    fixture.report("blocked");
    let opened = next_message_of_type(device, "agent_request.opened").await;
    opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recorded_three_question_call_is_read_and_answered_with_write_in_text_containing_a_comma() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, THREE, 8, 9).await;
    fixture.herdr.script_screens(three_question_screens());
    fixture.write_result_after(8, recorded_step(THREE, 10));

    let result = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple"], "text": "芒果, 還有 kiwi"}, {"text": "烏龍茶(冰的)"}, {"selected": ["Evening"]}]),
    )
    .await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    assert_eq!(
        fixture.send_calls(),
        [
            keys(&["1", "4"]),
            json!({"text": "芒果, 還有 kiwi"}),
            keys(&["enter"]),
            keys(&["3"]),
            json!({"text": "烏龍茶(冰的)"}),
            keys(&["enter"]),
            keys(&["down"]),
            keys(&["enter"]),
        ]
    );
}

// MARK: - 真 TUI 錄製(Antigravity CLI 1.6.1,fixtures/antigravity-1.6.1/;purrdr.host#387)

fn capture_161(file: &str) -> String {
    std::fs::read_to_string(support::package_directory().join("../../fixtures/antigravity-1.6.1").join(file)).unwrap()
}

fn recorded_step_161(file: &str, step_index: i64) -> Value {
    capture_161(file)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|step| step["step_index"] == step_index)
        .unwrap_or_else(|| panic!("{file} 沒有 step {step_index}"))
}

/// 1.6.1 錄製檔裡標題是 `label` 的畫面(標題是錄製時取的名字,每個只出現一次)。
fn recorded_screen_161(file: &str, label: &str) -> String {
    capture_161(file)
        .split("===== SCREEN: ")
        .skip(1)
        .find(|section| section.split_once(" =====\n").is_some_and(|(title, _)| title.ends_with(label)))
        .unwrap_or_else(|| panic!("{file} 沒有「{label}」"))
        .split_once('\n')
        .unwrap()
        .1
        .split("===== END =====")
        .next()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_1_6_1_three_question_call_opens_a_request_from_the_transcript_and_is_answered_through_the_new_screens() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    // 提問走對話紀錄(路徑 A):1.6.1 的 ask_question 呼叫(args.questions 是 JSON 字串)讀得到題目與選項。
    fixture.append(&recorded_step_161("agy-transcript.jsonl", 4));
    fixture.append(&recorded_step_161("agy-transcript.jsonl", 5));
    fixture.report("blocked");
    let opened = next_message_of_type(&mut device, "agent_request.opened").await;
    let questions = &opened["agent_request"]["question"]["questions"];
    assert_eq!(questions[0]["question"], "Which fruits do you want?", "{opened}");
    assert_eq!(questions[0]["multi_select"], true);
    assert_eq!(questions[1]["question"], "Which drink?");
    assert_eq!(questions[2]["options"][1]["label"], "Evening");
    let id = opened["agent_request"]["agent_request_id"].as_str().unwrap().to_owned();

    let file = "agy-c-three-mixed-write-in.txt";
    fixture.herdr.script_screens(
        [
            "three Q1 shown",
            "Q1 write-in 4",
            "Q1 type text",
            "Q1 submit",
            "Q2 write-in 3",
            "Q2 type text",
            "Q2 submit",
            "Q3 down",
            "Q3 submit all",
        ]
        .map(|label| recorded_screen_161(file, label))
        .to_vec(),
    );
    fixture.write_result_after(8, recorded_step_161("agy-transcript.jsonl", 6));

    let result = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple"], "text": "mango, plus kiwi"}, {"text": "oolong (iced)"}, {"selected": ["Evening"]}]),
    )
    .await;

    assert_eq!(result["outcome"], "adopted", "{result}");
    assert_eq!(
        fixture.send_calls(),
        [
            keys(&["1", "4"]),
            json!({"text": "mango, plus kiwi"}),
            keys(&["enter"]),
            keys(&["3"]),
            json!({"text": "oolong (iced)"}),
            keys(&["enter"]),
            keys(&["down"]),
            keys(&["enter"]),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_write_in_box_stops_before_enter_even_when_the_text_equals_an_option_label() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, THREE, 8, 9).await;
    // 文字沒進輸入框(Your answer: 下面是空的);"Banana" 在選項裡出現過，不能拿它當作文字已輸入。
    let empty_box = recorded_screen(THREE, "after Q1 write-in 4 again", 0);
    fixture.herdr.script_screens(vec![recorded_screen(THREE, "before Q1 toggle 1", 0), empty_box]);

    let result = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple"], "text": "Banana"}, {"selected": ["Tea"]}, {"selected": ["Evening"]}]),
    )
    .await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(result["leftover_input"], true);
    assert_eq!(
        fixture.send_calls(),
        [keys(&["1", "4"]), json!({"text": "Banana"})],
        "輸入框是空的，Enter 會直接送出這題:不送"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_part_of_the_text_in_the_write_in_box_stops_before_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, THREE, 8, 9).await;
    let typed = recorded_screen(THREE, "after Q1 type text", 1);
    fixture.herdr.script_screens(vec![
        recorded_screen(THREE, "before Q1 toggle 1", 0),
        recorded_screen(THREE, "after Q1 write-in 4 again", 0),
        typed,
    ]);

    let result = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple"], "text": "芒果, 還有 kiwi 而且更多"}, {"selected": ["Tea"]}, {"selected": ["Evening"]}]),
    )
    .await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert_eq!(result["leftover_input"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recorded_single_question_skip_is_adopted_when_cancelling() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, "agy-transcript.jsonl", 12, 13).await;
    let box_screen = recorded_screen("agy-d-esc-skip.txt", "after enter prompt", 0);
    fixture.herdr.script_screens(vec![box_screen.clone(), box_screen]);
    fixture.write_result_after(1, recorded_step("agy-transcript.jsonl", 14));

    let result = reply_to(
        &mut device,
        "q2",
        json!({"type": "question.answer", "request_id": "q2", "agent_request_id": id, "action": "cancel", "answers": []}),
    )
    .await;

    assert_eq!(result["outcome"], "adopted", "A1: User Skipped 是略過:{result}");
    assert_eq!(fixture.send_calls(), [keys(&["esc"])]);
}

#[tokio::test(flavor = "multi_thread")]
async fn skipping_the_rest_after_the_first_question_was_answered_is_adopted_when_cancelling() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, "agy-transcript.jsonl", 16, 17).await;
    let second_question = recorded_screen("agy-d2-esc-skip-after-first-answer.txt", "before Q2 skip", 0);
    fixture.herdr.script_screens(vec![second_question.clone(), second_question]);
    fixture.write_result_after(1, recorded_step("agy-transcript.jsonl", 18));

    let result = reply_to(
        &mut device,
        "q2",
        json!({"type": "question.answer", "request_id": "q2", "agent_request_id": id, "action": "cancel", "answers": []}),
    )
    .await;

    assert_eq!(result["outcome"], "adopted", "A1: Tainan／A2: User Skipped:{result}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_skip_after_sending_an_answer_means_the_question_was_gone() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, "agy-transcript.jsonl", 12, 13).await;
    let box_screen = recorded_screen("agy-d-esc-skip.txt", "after enter prompt", 0);
    fixture.herdr.script_screens(vec![box_screen.clone(), box_screen]);
    fixture.write_result_after(1, recorded_step("agy-transcript.jsonl", 14));

    let result = answer(&mut device, &id, json!([{"selected": ["Spring"]}])).await;

    assert_eq!(result["outcome"], "gone", "{result}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_text_with_commas_that_cannot_be_told_apart_from_options_is_never_reported_as_answered_elsewhere() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = fixture.asked(&mut device, &one_fruit()).await;
    fixture.herdr.script_screens(vec![
        fruit_box(1, 1, &[], ""),
        fruit_box(1, 1, &[1], ""),
        fruit_box(1, 1, &[1], "a, b"),
        fruit_box(1, 1, &[1], "a, b"),
    ]);
    // 結果的文字部分和送出的不同，但含逗號、無法切開哪段是選項哪段是文字:不下「被別人答掉」的結論。
    fixture.write_result_after(3, result_step(16, "A1: Apple, a, c"));

    let result = answer(&mut device, &id, json!([{"selected": ["Apple"], "text": "a, b"}])).await;

    assert_eq!(result["outcome"], "unconfirmed", "{result}");
    assert!(result.get("actual_answers").is_none(), "{result}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_in_box_that_already_holds_longer_text_stops_before_enter() {
    let fixture = Fixture::start().await;
    let mut device = fixture.device().await;
    let id = asked_with_recorded(&fixture, &mut device, THREE, 8, 9).await;
    fixture.herdr.script_screens(vec![
        recorded_screen(THREE, "before Q1 toggle 1", 0),
        recorded_screen(THREE, "after Q1 write-in 4 again", 0),
        recorded_screen(THREE, "after Q1 type text", 1),
    ]);

    let result = answer(
        &mut device,
        &id,
        json!([{"selected": ["Apple"], "text": "芒果"}, {"selected": ["Tea"]}, {"selected": ["Evening"]}]),
    )
    .await;

    assert_eq!(result["outcome"], "unconfirmed", "輸入框裡的文字比要送的長，不是我們打的:{result}");
    assert_eq!(result["leftover_input"], true);
}

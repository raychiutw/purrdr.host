use std::time::Duration;

use serde_json::{Value, json};

use crate::support::fake_orca::{Answer, FakeOrca};
use crate::support::{HANG_LIMIT, TestClient, TestHostService, package_directory, start_service_paired_with_orca, unique_socket};

const PANE_KEY: &str = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
const PANE: &str = "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da";
const SESSION: &str = "root-t";

fn file(path: &str) -> String {
    std::fs::read_to_string(package_directory().join("../..").join(path)).unwrap()
}

fn case(name: &str) -> String {
    let cases: Value = serde_json::from_str(&file("protocol/screen-prompt-cases.json")).unwrap();
    let case = cases["cases"].as_array().unwrap().iter().find(|case| case["name"] == name).unwrap();
    case["screen"].as_str().unwrap().to_owned()
}

fn recording(path: &str, title: &str) -> String {
    let text = file(path);
    let (_, rest) = text.split_once(&format!("===== SCREEN: {title}")).unwrap();
    let (_, screen) = rest.split_once("=====\n").unwrap();
    screen.split_once("===== END =====").unwrap().0.to_owned()
}

fn claude_recording(title: &str) -> String {
    recording("fixtures/claude-2.1.334/claude-b-multi-with-other.txt", title)
}

fn codex_recording(title: &str) -> String {
    recording("fixtures/codex-0.178.0/codex-b-two-questions-write-in.txt", title)
}

fn stop_screen(name: &str) -> String {
    file(&format!("protocol/agent-stop-screens/{name}.txt"))
}

fn composer(draft: &str) -> String {
    let screen = file("protocol/agent-controls-switch-screens/claude-composer-placeholder.txt");
    let hint = "\u{1b}[2mTry \"refactor <filepath>\"";
    assert!(screen.contains(hint));
    if draft.is_empty() { screen } else { screen.replace(hint, draft) }
}

fn claude_approval() -> String {
    let menu = " ❯ 1. Yes\n   2. Yes, and don't ask again for: touch *\n   3. Yes, and switch to auto mode\n   4. No\n";
    let screen = case("claude-bash-permission");
    let (before, _) = screen.split_once(" ❯ 1. Yes").unwrap();
    format!("{before}{menu}")
}

async fn orca_with(agent: &str, screen: &str) -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_agent_terminal(PANE_KEY, SESSION, agent, screen);
    orca
}

async fn asking(agent: &str, screen: &str) -> FakeOrca {
    let orca = orca_with(agent, screen).await;
    orca.change_row(SESSION, json!({"state": "waiting"}));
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
    agent_until(&mut client, |agent| agent["pane_id"] == PANE).await;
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

async fn request(client: &mut TestClient, message: Value) -> Value {
    let request_id = message["request_id"].clone();
    client.send(message).await;
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["request_id"] == request_id && reply["type"] != "request.accepted" {
            return reply;
        }
    }
}

async fn pending(client: &mut TestClient) -> Vec<Value> {
    let subscribe = json!({"type": "agent_requests.subscribe", "request_id": "subscribe", "stream_id": "requests", "kinds": ["permission", "question"]});
    let reply = request(client, subscribe).await;
    let unsubscribe = json!({"type": "agent_requests.unsubscribe", "request_id": "unsubscribe", "stream_id": "requests"});
    request(client, unsubscribe).await;
    reply["pending"].as_array().unwrap_or_else(|| panic!("{reply}")).clone()
}

async fn asked_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if let Some(asked) = pending(client).await.pop().filter(&condition) {
            return asked;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("一直沒有等待回答的請求");
}

async fn asked(client: &mut TestClient) -> Value {
    asked_until(client, |_| true).await
}

fn choose(asked: &Value, option_index: i64) -> Value {
    json!({"type": "permission.answer", "request_id": "answer", "agent_request_id": asked["agent_request_id"],
        "decision": "claude_option", "option_index": option_index})
}

fn reply_to(asked: &Value, answer: Value) -> Value {
    json!({"type": "question.answer", "request_id": "answer", "agent_request_id": asked["agent_request_id"], "action": "answer", "answers": [answer]})
}

async fn send(client: &mut TestClient, text: &str) -> Value {
    request(
        client,
        json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": PANE, "text": text, "expected_session": SESSION}),
    )
    .await
}

async fn stop(client: &mut TestClient) -> Value {
    request(
        client,
        json!({"type": "agent.stop", "request_id": "stop", "pane_id": PANE, "target": "turn", "expected_session": SESSION}),
    )
    .await
}

fn labels(asked: &Value) -> Vec<&str> {
    let options = asked["permission"]["options"].as_array().unwrap();
    options.iter().map(|option| option["label"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn the_number_of_a_refusal_is_read_from_the_screen() {
    let orca = asking("claude", &claude_approval()).await;
    orca.react(PANE_KEY, "4", &composer(""));
    let (service, mut client) = app(&orca).await;

    let asked = asked(&mut client).await;
    assert_eq!(asked["source"], "agent_source");
    assert_eq!(asked["permission"]["tool_name"], "Bash command");
    assert_eq!(
        asked["permission"]["tool_input_json"],
        "Do you want to proceed?\n\nnpm test -- --runInBand forecast\nRun the forecast unit tests"
    );
    assert_eq!(
        labels(&asked),
        ["Yes", "Yes, and don't ask again for: touch *", "Yes, and switch to auto mode", "No"]
    );
    assert_eq!(asked["permission"]["options"][3]["semantic"], "deny");
    let reply = request(&mut client, choose(&asked, 3)).await;

    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(orca.typed_pieces(), ["4"]);
    assert_eq!(pending(&mut client).await, Vec::<Value>::new());
    assert_eq!(orca.terminal_size(PANE_KEY), (170, 50));
    for request in orca.received() {
        assert!(!request.to_string().contains("viewport"), "{request}");
    }
    let audit = service.audit_log();
    assert!(audit.contains("permission.answer") && !audit.contains("forecast"), "{audit}");
}

#[tokio::test]
async fn codex_gets_enter_only_after_the_cursor_reached_the_option() {
    let approval = case("codex-real-0.178.0-command-approval");
    let moved = approval.replace("› 1. Yes", "  1. Yes").replace("  3. No", "› 3. No");
    let orca = asking("codex", &approval).await;
    orca.react(PANE_KEY, "3", &moved);
    orca.react(
        PANE_KEY,
        "\r",
        &recording("fixtures/codex-0.178.0/codex-approval-command.txt", "approval after esc"),
    );
    let (_service, mut client) = app(&orca).await;

    let asked = asked(&mut client).await;
    assert_eq!(asked["permission"]["tool_name"], "Would you like to run the following command?");
    let input = asked["permission"]["tool_input_json"].as_str().unwrap();
    assert!(input.ends_with("$ touch purrdr-approval-test.txt"), "{input}");
    assert_eq!(request(&mut client, choose(&asked, 2)).await["outcome"], "delivered");

    assert_eq!(orca.typed_pieces(), ["3", "\r"]);
}

#[tokio::test]
async fn codex_denies_without_claiming_the_reason_was_delivered() {
    let orca = asking("codex", &case("codex-real-0.178.0-command-approval")).await;
    orca.react(
        PANE_KEY,
        "3",
        &recording("fixtures/codex-0.178.0/codex-approval-command.txt", "approval after esc"),
    );
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;
    assert_eq!(asked["permission"]["options"][2]["accepts_text"], Value::Null);

    let mut answer = choose(&asked, 2);
    answer["message"] = json!("不要建立檔案");
    let reply = request(&mut client, answer).await;

    assert_eq!(
        (&reply["outcome"], &reply["message_delivered"]),
        (&json!("delivered"), &json!(false)),
        "{reply}"
    );
    assert_eq!(orca.typed_pieces(), ["3"]);
}

#[tokio::test]
async fn no_enter_follows_a_digit_that_already_answered() {
    let approval = case("codex-real-0.178.0-command-approval");
    let next = approval.replace("touch purrdr-approval-test.txt", "rm -rf build");
    let orca = asking("codex", &approval).await;
    orca.react(PANE_KEY, "3", &next);
    let (_service, mut client) = app(&orca).await;
    let first = asked(&mut client).await;

    assert_eq!(request(&mut client, choose(&first, 2)).await["outcome"], "delivered");

    assert_eq!(orca.typed_pieces(), ["3"]);
    let second = asked_until(&mut client, |asked| asked["agent_request_id"] != first["agent_request_id"]).await;
    assert!(second["permission"]["tool_input_json"].as_str().unwrap().contains("rm -rf build"));
}

#[tokio::test]
async fn the_highlighted_option_is_taken_with_enter_alone() {
    let orca = asking("codex", &case("codex-real-0.178.0-command-approval")).await;
    orca.react(
        PANE_KEY,
        "\r",
        &recording("fixtures/codex-0.178.0/codex-approval-command.txt", "approval after esc"),
    );
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    assert_eq!(request(&mut client, choose(&asked, 0)).await["outcome"], "delivered");
    assert_eq!(orca.typed_pieces(), ["\r"]);
}

#[tokio::test]
async fn a_question_takes_an_option() {
    let orca = asking("claude", &case("claude-real-2.1.356-single-select")).await;
    orca.react(PANE_KEY, "2", &composer(""));
    let (_service, mut client) = app(&orca).await;

    let asked = asked(&mut client).await;
    assert_eq!(
        asked["question"]["questions"],
        json!([{"question": "Pick a color", "header": "Ask · Color", "multi_select": false, "options": [{"label": "Red"}, {"label": "Blue"}]}])
    );
    let reply = request(&mut client, reply_to(&asked, json!({"selected": ["Blue"]}))).await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(orca.typed_pieces(), ["2"]);
}

#[tokio::test]
async fn custom_text_is_submitted_once_it_is_seen_in_its_row() {
    let words = "烏龍茶(冰的)";
    let orca = asking("claude", &claude_recording("before Q2 down x2")).await;
    orca.react(PANE_KEY, "3", &claude_recording("after Q2 down x2"));
    orca.react(PANE_KEY, words, &claude_recording("after Q2 type text"));
    orca.react(PANE_KEY, "\r", &claude_recording("after Q2 enter"));
    let (_service, mut client) = app(&orca).await;
    let first = asked(&mut client).await;

    let reply = request(&mut client, reply_to(&first, json!({"text": words}))).await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(orca.typed_pieces(), ["3", words, "\r"]);
    let review = asked_until(&mut client, |asked| asked["agent_request_id"] != first["agent_request_id"]).await;
    assert_eq!(review["question"]["questions"][0]["options"][0]["label"], "Submit answers");
}

#[tokio::test]
async fn codex_custom_text_goes_into_its_own_row() {
    let words = "Kaohsiung, via HSR";
    let orca = asking("codex", &codex_recording("two Q1 popup")).await;
    orca.react(PANE_KEY, "3", &codex_recording("two Q1 after key 3"));
    orca.react(PANE_KEY, words, &codex_recording("two Q1 typed other"));
    orca.react(PANE_KEY, "\r", &codex_recording("two Q1 after enter"));
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    assert_eq!(request(&mut client, reply_to(&asked, json!({"text": words}))).await["outcome"], "adopted");
    assert_eq!(orca.typed_pieces(), ["3", words, "\r"]);
}

#[tokio::test]
async fn text_never_joins_what_someone_is_typing_in_the_terminal() {
    let orca = asking("codex", &codex_recording("two Q1 typed other")).await;
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    let reply = request(&mut client, reply_to(&asked, json!({"text": "Taichung"}))).await;

    assert_eq!(reply["code"], "agent_action_refused", "{reply}");
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
}

#[tokio::test]
async fn a_reason_goes_to_the_composer_when_the_refusal_closed_the_menu() {
    let orca = asking("claude", &case("claude-bash-permission")).await;
    orca.react(PANE_KEY, "3", &composer(""));
    orca.react(PANE_KEY, "\u{1b}[200~先跑測試\u{1b}[201~", &composer("\u{1b}[0m先跑測試"));
    orca.react(PANE_KEY, "\r", &composer(""));
    let (_service, mut client) = app(&orca).await;
    let mut denied = choose(&asked(&mut client).await, 2);
    denied["message"] = json!("先跑測試");

    let reply = request(&mut client, denied).await;

    assert_eq!((&reply["outcome"], &reply["message_delivered"]), (&json!("delivered"), &json!(true)), "{reply}");
    assert_eq!(orca.typed_pieces(), ["3", "\u{1b}[200~先跑測試\u{1b}[201~", "\r"]);
}

#[tokio::test]
async fn an_answer_for_a_screen_that_changed_types_nothing() {
    let orca = asking("claude", &claude_approval()).await;
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    orca.show(PANE_KEY, &claude_approval().replace("npm test", "npm publish"));
    let reply = request(&mut client, choose(&asked, 0)).await;

    assert!(reply["code"] == "agent_request_changed" || reply["code"] == "agent_request_unknown", "{reply}");
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
    assert_eq!(orca.terminal_viewers(PANE_KEY).1, 0);
}

#[tokio::test]
async fn an_answer_survives_a_menu_that_is_being_redrawn() {
    let orca = asking("claude", &claude_approval()).await;
    orca.react(PANE_KEY, "4", &composer(""));
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    orca.show(PANE_KEY, "");
    let redrawn = async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        orca.show(PANE_KEY, &claude_approval());
    };
    let (reply, ()) = tokio::join!(request(&mut client, choose(&asked, 3)), redrawn);

    assert_eq!(reply["outcome"], "delivered", "{reply}");
    assert_eq!(orca.typed_pieces(), ["4"]);
}

#[tokio::test]
async fn an_unproven_answer_is_said_to_be_so_and_not_repeated() {
    let orca = asking("claude", &claude_approval()).await;
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    let reply = request(&mut client, choose(&asked, 0)).await;

    assert_eq!(reply["outcome"], "unconfirmed", "{reply}");
    assert_eq!(orca.typed_pieces(), ["1"]);
}

#[tokio::test]
async fn a_prompt_that_cannot_be_read_whole_is_left_to_orca() {
    let multi = case("claude-real-2.1.356-multi-select");
    let offscreen = case("details-offscreen");
    let bare = " Do you want to proceed?\n ❯ 1. Yes\n   2. No\n".to_owned();
    let many = case("claude-many-options");
    let queued = case("codex-real-0.178.0-async-question-queued-is-unknown");
    let history = format!("❯ 1. 改標題\n  2. 跑測試\n\n{}", composer(""));
    for (agent, screen) in [
        ("claude", multi),
        ("claude", offscreen),
        ("claude", bare),
        ("claude", many),
        ("codex", queued),
        ("claude", history),
        ("codex", "› 1. 改標題\n  2. 跑測試\n\n• Done\n\n› Ask Codex to do anything\n".to_owned()),
    ] {
        let orca = asking(agent, &screen).await;
        let (_service, mut client) = app(&orca).await;

        let agent = agent_until(&mut client, |agent| {
            agent["status"] == "blocked" && !agent["capabilities"].as_array().unwrap().contains(&json!("answer"))
        })
        .await;

        assert!(agent["capabilities"].as_array().unwrap().contains(&json!("terminal")), "{screen}");
        assert_eq!(pending(&mut client).await, Vec::<Value>::new(), "{screen}");
        assert_eq!(orca.typed_pieces(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn the_same_approval_asked_again_is_a_new_request() {
    let orca = asking("claude", &claude_approval()).await;
    orca.react(PANE_KEY, "1", &composer(""));
    let (_service, mut client) = app(&orca).await;
    let first = asked(&mut client).await;
    assert_eq!(request(&mut client, choose(&first, 0)).await["outcome"], "delivered");

    orca.show(PANE_KEY, &claude_approval());

    let second = asked(&mut client).await;
    assert_ne!(second["agent_request_id"], first["agent_request_id"]);
    let late = request(&mut client, choose(&first, 3)).await;
    assert_ne!(late["outcome"], "delivered", "{late}");
    assert_eq!(orca.typed_pieces(), ["1"]);
}

#[tokio::test]
async fn a_read_only_device_sees_the_request_but_nothing_takes_the_right_to_type() {
    let orca = asking("claude", &claude_approval()).await;
    let (service, _writer) = app(&orca).await;
    let token = service.pair_device("借出的 iPad", true).device_token;
    let mut reader = connect(&service, &token).await;

    let asked = asked(&mut reader).await;
    assert_eq!(request(&mut reader, choose(&asked, 0)).await["code"], "read_only_device");
    assert_eq!(send(&mut reader, "繼續").await["code"], "read_only_device");
    assert_eq!(stop(&mut reader).await["code"], "read_only_device");

    let subscribed = orca.requests("terminal.subscribe");
    assert!(!subscribed.is_empty());
    assert!(subscribed.iter().all(|request| request["params"]["client"]["type"] == "desktop"));
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
}

#[tokio::test]
async fn the_screen_is_followed_only_while_the_agent_waits() {
    let orca = orca_with("claude", &stop_screen("main-running")).await;
    let (_service, mut client) = app(&orca).await;
    let agent = agent_until(&mut client, |_| true).await;
    assert_eq!(agent["capabilities"], json!(["terminal", "send", "stop", "answer"]));
    assert_eq!(orca.requests("terminal.subscribe"), Vec::<Value>::new());

    orca.show(PANE_KEY, &claude_approval());
    orca.change_row(SESSION, json!({"state": "waiting"}));
    asked(&mut client).await;
    assert_eq!(orca.terminal_viewers(PANE_KEY), (1, 0));

    orca.change_row(SESSION, json!({"state": "working"}));
    agent_until(&mut client, |agent| agent["status"] == "working").await;
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if orca.terminal_viewers(PANE_KEY) == (0, 0) {
            assert_eq!(pending(&mut client).await, Vec::<Value>::new());
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("沒有放開訂閱");
}

#[tokio::test]
async fn a_message_is_typed_into_an_empty_composer_and_then_submitted() {
    let pasted = "\u{1b}[200~第一行\r第二行\u{1b}[201~";
    let orca = orca_with("claude", &composer("")).await;
    orca.react(PANE_KEY, pasted, &composer("\u{1b}[0m第一行\n  第二行"));
    orca.react(PANE_KEY, "\r", &composer(""));
    let (_service, mut client) = app(&orca).await;

    let reply = send(&mut client, "第一行\n第二行\n").await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
    assert_eq!(orca.typed_pieces(), [pasted, "\r"]);
}

#[tokio::test]
async fn a_message_never_lands_in_a_menu_or_a_draft() {
    for (screen, reason) in [
        (composer("\u{1b}[0m使用者的草稿"), "the terminal has an unsent draft"),
        (claude_approval(), "the agent is waiting for an answer"),
        (stop_screen("model-panel"), "a panel is open in the terminal"),
        ("$ ".to_owned(), "the screen could not be read"),
    ] {
        let orca = orca_with("claude", &screen).await;
        let (_service, mut client) = app(&orca).await;

        let reply = send(&mut client, "1").await;

        assert_eq!(reply["code"], "agent_action_refused", "{reply}");
        assert_eq!(reply["message"], reason, "{reply}");
        assert_eq!(orca.typed_pieces(), Vec::<String>::new());
        assert_eq!(orca.terminal_viewers(PANE_KEY).1, 0);
    }
}

#[tokio::test]
async fn a_message_mixed_with_someone_elses_typing_is_not_submitted() {
    let orca = orca_with("claude", &composer("")).await;
    orca.react(PANE_KEY, "\u{1b}[200~go on\u{1b}[201~", &composer("\u{1b}[0mrm go on"));
    let (_service, mut client) = app(&orca).await;

    let reply = send(&mut client, "go on").await;

    assert_eq!(reply["outcome"], "unproven", "{reply}");
    assert_eq!(orca.typed_pieces(), ["\u{1b}[200~go on\u{1b}[201~", &"\u{7f}".repeat(5)]);
}

#[tokio::test]
async fn escape_sequences_and_shell_commands_are_not_typed() {
    let orca = orca_with("claude", &composer("")).await;
    let (_service, mut client) = app(&orca).await;

    for text in ["a\u{1b}[201~\r1", "!rm -rf build", "a\u{3}"] {
        assert_eq!(send(&mut client, text).await["code"], "agent_action_refused", "{text:?}");
    }
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
}

#[tokio::test]
async fn another_conversation_receives_nothing() {
    let orca = orca_with("claude", &composer("")).await;
    let (_service, mut client) = app(&orca).await;

    orca.change_row(SESSION, json!({"orcaSessionId": "root-next"}));

    assert_eq!(send(&mut client, "繼續").await["code"], "pane_changed");
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
}

#[tokio::test]
async fn escape_stops_the_running_turn() {
    let orca = orca_with("claude", &stop_screen("main-running")).await;
    orca.react(PANE_KEY, "\u{1b}", &stop_screen("background-stopped"));
    let (_service, mut client) = app(&orca).await;

    assert_eq!(stop(&mut client).await["outcome"], "stopped");
    assert_eq!(orca.typed_pieces(), ["\u{1b}"]);
}

#[tokio::test]
async fn nothing_is_pressed_when_there_is_no_turn_to_stop() {
    let orca = orca_with("claude", &claude_approval()).await;
    orca.change_row(SESSION, json!({"state": "waiting"}));
    let (_service, mut client) = app(&orca).await;
    assert_eq!(stop(&mut client).await["message"], "the agent is waiting for an answer");

    orca.change_row(SESSION, json!({"state": "done"}));
    orca.show(PANE_KEY, &composer(""));
    let reply = stop(&mut client).await;

    assert_eq!(
        (&reply["code"], &reply["message"]),
        (&json!("agent_action_refused"), &json!("no turn is running")),
        "{reply}"
    );
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
}

#[tokio::test]
async fn a_key_orca_did_not_take_did_nothing_and_a_lost_one_is_unproven() {
    let orca = asking("claude", &claude_approval()).await;
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    orca.answer_actions(Some(Answer::Result(
        json!({"send": {"handle": "term_1", "accepted": false, "bytesWritten": 0}}),
    )));
    assert_eq!(request(&mut client, choose(&asked, 0)).await["code"], "agent_action_refused");
    orca.answer_actions(Some(Answer::Error(json!({"code": "runtime_error", "message": ""}))));
    assert_eq!(request(&mut client, choose(&asked, 0)).await["outcome"], "unconfirmed");
}

#[tokio::test]
async fn only_agents_whose_screen_is_understood_offer_actions() {
    for (agent, capabilities) in [
        ("claude", json!(["terminal", "send", "stop", "answer"])),
        ("codex", json!(["terminal", "answer"])),
        ("antigravity", json!(["terminal", "answer"])),
        ("grok", json!(["terminal"])),
        ("gemini", json!(["terminal"])),
    ] {
        let orca = orca_with(agent, "").await;
        let (_service, mut client) = app(&orca).await;
        assert_eq!(agent_until(&mut client, |_| true).await["capabilities"], capabilities, "{agent}");
    }
}

#[tokio::test]
async fn a_blocked_agent_whose_menu_is_not_drawn_yet_is_not_given_up() {
    let orca = orca_with("claude", &stop_screen("main-running")).await;
    let (_service, mut client) = app(&orca).await;
    orca.change_row(SESSION, json!({"state": "waiting"}));
    agent_until(&mut client, |agent| agent["status"] == "blocked").await;

    orca.show(PANE_KEY, &claude_approval());

    let asked = asked(&mut client).await;
    assert_eq!(asked["permission"]["options"].as_array().unwrap().len(), 4);
    let agent = agent_until(&mut client, |_| true).await;
    assert!(agent["capabilities"].as_array().unwrap().contains(&json!("answer")));
}

#[tokio::test]
async fn two_actions_in_one_terminal_never_interleave() {
    let orca = orca_with("claude", &composer("")).await;
    for words in ["one", "two"] {
        orca.react(PANE_KEY, &format!("\u{1b}[200~{words}\u{1b}[201~"), &composer(&format!("\u{1b}[0m{words}")));
    }
    orca.react(PANE_KEY, "\r", &composer(""));
    let (service, mut first) = app(&orca).await;
    let token = service.pair_device("另一支手機", false).device_token;
    let mut second = connect(&service, &token).await;

    let (one, two) = tokio::join!(send(&mut first, "one"), send(&mut second, "two"));

    assert_eq!((&one["outcome"], &two["outcome"]), (&json!("accepted"), &json!("accepted")), "{one} {two}");
    let typed = orca.typed_pieces();
    assert_eq!(typed.len(), 4);
    assert_eq!((typed[1].as_str(), typed[3].as_str()), ("\r", "\r"), "{typed:?}");
}

#[tokio::test]
async fn one_terminal_agent_can_be_read_answered_messaged_and_stopped() {
    let orca = orca_with("claude", &stop_screen("main-running")).await;
    orca.name_conversation(PANE_KEY);
    orca.say_in_terminal(SESSION, "user", "整理專案");
    orca.react(PANE_KEY, "\u{1b}", &composer(""));
    orca.react(PANE_KEY, "\u{1b}[200~go on\u{1b}[201~", &composer("\u{1b}[0mgo on"));
    orca.react(PANE_KEY, "\r", &composer(""));
    orca.react(PANE_KEY, "4", &composer(""));
    let (_service, mut client) = app(&orca).await;
    let everything = json!(["read", "terminal", "send", "stop", "answer"]);
    let agent = agent_until(&mut client, |agent| agent["capabilities"] == everything).await;

    assert_eq!(stop(&mut client).await["outcome"], "stopped");
    assert_eq!(send(&mut client, "go on").await["outcome"], "accepted");
    orca.show(PANE_KEY, &claude_approval());
    orca.change_row(SESSION, json!({"state": "waiting"}));
    let asked = asked(&mut client).await;
    let blocked = agent_until(&mut client, |agent| agent["status"] == "blocked").await;
    assert_eq!(blocked["capabilities"], everything);
    assert_eq!(request(&mut client, choose(&asked, 3)).await["outcome"], "delivered");
    let open = json!({"type": "conversation.open", "request_id": "open", "stream_id": "conversation", "conversation": agent["conversation"], "limit": 50});
    let opened = request(&mut client, open).await;

    assert!(opened.to_string().contains("整理專案"), "{opened}");
}

#[tokio::test]
async fn a_conversation_stays_readable_when_the_menu_is_left_to_orca() {
    let orca = asking("claude", &case("claude-real-2.1.356-multi-select")).await;
    orca.name_conversation(PANE_KEY);
    let (_service, mut client) = app(&orca).await;

    let left_to_orca = json!(["read", "terminal", "send", "stop"]);
    agent_until(&mut client, |agent| agent["status"] == "blocked" && agent["capabilities"] == left_to_orca).await;
}

fn claude_question(cursor: usize, last: &str) -> String {
    let rows = ["Red", "Blue", "Green", last];
    let mut screen = format!("❯ pick for me\n{}\n Ask · Color\n\n Pick a color\n\n", "─".repeat(80));
    for (index, row) in rows.iter().enumerate() {
        let pointer = if index == cursor { "❯" } else { " " };
        screen += &format!(" {pointer} {}. {row}\n", index + 1);
    }
    let action = if cursor == 3 { "submit · ctrl+g to edit in Vim" } else { "select" };
    screen + &format!("\n ↑/↓ to navigate · enter to {action} · esc to cancel\n")
}

#[tokio::test]
async fn a_choice_is_reached_with_arrows_when_the_cursor_is_in_the_write_in_field() {
    let orca = asking("claude", &claude_question(3, "Type something else")).await;
    orca.react(PANE_KEY, "\u{1b}[A\u{1b}[A", &claude_question(1, "Type something else"));
    orca.react(PANE_KEY, "\r", &composer(""));
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    let reply = request(&mut client, reply_to(&asked, json!({"selected": ["Blue"]}))).await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(orca.typed_pieces(), ["\u{1b}[A\u{1b}[A", "\r"]);
}

#[tokio::test]
async fn a_choice_is_refused_while_someone_is_writing_their_own_answer() {
    let orca = asking("claude", &claude_question(3, "purple")).await;
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    let reply = request(&mut client, reply_to(&asked, json!({"selected": ["Blue"]}))).await;

    assert_eq!(reply["code"], "agent_action_refused", "{reply}");
    assert_eq!(orca.typed_pieces(), Vec::<String>::new());
}

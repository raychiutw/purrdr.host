//! `purrdr-host-service antigravity-hook`:Antigravity 的 `PreToolUse` hook 指令(raychiutw/purrdr.host#207)。
//! 把工具呼叫轉成手機核准:允許 → `auto_approve`、拒絕(可帶理由)→ `deny`;沒有回答(沒有裝置在等、逾時、
//! Agent 離開、主機服務停掉)就什麼都不輸出，Antigravity 照自己的規則決定(需要時在 TUI 問)。
//!
//! 外部行為只看子行程的結束碼與輸出，以及主機服務送給裝置的訊息(家目錄是暫存資料夾，絕不碰真正的家目錄)。
//! hook 輸入與輸出格式見 `fixtures/antigravity-1.5.25/hooks/README.md`(agy 1.5.25 實測)。

use crate::support;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use purrdr_host_service::running_service;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

const CONVERSATION: &str = "36cc25dd-b452-42f1-b51a-53e64eda0406";
const COMMAND: &str = "rm -f ../outside.txt";

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join(".purrdr/host-service");
        std::fs::create_dir_all(&state).unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let service = start_file_service(
            herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(home.path().to_owned()),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(state.clone()),
            },
        )
        .await;
        running_service::write(&state, service.local_addr().port()).unwrap();
        Fixture { home, _herdr: herdr, service }
    }

    /// agy 交給 hook 的 `transcriptPath`(實測是 brain 底下的 `transcript_full.jsonl`)。
    fn transcript_path(&self) -> PathBuf {
        self.home.path().join(format!(
            ".gemini/antigravity-cli/brain/{CONVERSATION}/.system_generated/logs/transcript_full.jsonl"
        ))
    }

    fn input(&self) -> String {
        hook_input(&self.transcript_path().to_string_lossy(), COMMAND)
    }
}

/// agy 1.5.25 實測的 `PreToolUse` 輸入(只換路徑與指令)。
fn hook_input(transcript_path: &str, command: &str) -> String {
    json!({
        "artifactDirectoryPath": "/Users/demo/.gemini/antigravity-cli/brain/36cc25dd-b452-42f1-b51a-53e64eda0406",
        "conversationId": CONVERSATION,
        "cwd": "/Users/demo/garden",
        "hookEventName": "PreToolUse",
        "lastUserInput": "清掉外面的檔案",
        "modelName": "gemini-4-neon-high",
        "rootConversationId": CONVERSATION,
        "stepIdx": 2,
        "toolCall": {
            "args": {"BypassSandbox": true, "CommandLine": command, "WaitMsBeforeAsync": 5000, "toolSummary": "Remove outside.txt file"},
            "id": "call_9324804400262298452",
            "name": "run_command"
        },
        "transcriptPath": transcript_path,
        "workspacePaths": ["/Users/demo/garden"]
    })
    .to_string()
}

struct HookRun {
    stdout: String,
    stderr: String,
    code: Option<i32>,
    elapsed: Duration,
}

fn hook_command(home: &Path, herdr_pane: Option<&str>) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_purrdr-host-service"));
    command
        .arg("antigravity-hook")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(pane) = herdr_pane {
        command.env("HERDR_ENV", "1").env("HERDR_PANE_ID", pane);
    }
    command
}

/// 子行程阻塞，所以放到 blocking 執行緒。
async fn run_hook(home: &Path, herdr_pane: Option<&str>, input: String) -> HookRun {
    let mut command = hook_command(home, herdr_pane);
    tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input.as_bytes());
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        HookRun {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            code: output.status.code(),
            elapsed: started.elapsed(),
        }
    })
    .await
    .unwrap()
}

/// 不輸出任何東西:agy 1.5.25 實測這時照自己的權限規則決定(需要時在 TUI 問);輸出 `{}` 反而會被當成拒絕。
fn assert_no_decision(run: &HookRun) {
    assert_eq!(run.code, Some(0));
    assert_eq!(run.stdout, "", "不做決定時不能輸出任何東西(連 {{}} 都不行，agy 會當成拒絕)");
    assert_eq!(run.stderr, "");
}

fn decision(run: &HookRun) -> Value {
    assert_eq!(run.code, Some(0));
    assert_eq!(run.stderr, "");
    serde_json::from_str(run.stdout.trim()).unwrap_or_else(|_| panic!("hook 輸出不是 JSON:{:?}", run.stdout))
}

async fn subscribed_device(service: &TestHostService) -> TestClient {
    let mut device = TestClient::connect(service).await;
    device
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;
    let reply = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "requests-1"}))
        .await;
    assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
    device
}

async fn receive_of_type(device: &mut TestClient, wanted: &str) -> Value {
    loop {
        let message = device.receive().await;
        if message["type"] == wanted {
            return message;
        }
    }
}

/// 開著 hook、等到裝置收到請求;回傳 hook 的 task 與請求。
async fn open_request(fixture: &Fixture, device: &mut TestClient) -> (tokio::task::JoinHandle<HookRun>, Value) {
    let home = fixture.home.path().to_owned();
    let input = fixture.input();
    let hook = tokio::spawn(async move { run_hook(&home, Some("w1:p6"), input).await });
    let opened = receive_of_type(device, "agent_request.opened").await;
    (hook, opened["agent_request"].clone())
}

async fn answer(device: &mut TestClient, request: &Value, answer: Value) -> Value {
    let mut message = json!({"type": "permission.answer", "request_id": "a1", "agent_request_id": request["agent_request_id"]});
    for (key, value) in answer.as_object().unwrap() {
        message[key] = value.clone();
    }
    device.request(message).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_call_reaches_the_phone_and_allow_lets_antigravity_run_it_without_asking() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;

    let (hook, request) = open_request(&fixture, &mut device).await;

    assert_eq!(request["kind"], "permission");
    assert_eq!(request["pane_id"], "w1:p6");
    assert_eq!(request["session_id"], CONVERSATION);
    assert_eq!(request["permission"]["tool_name"], "run_command");
    let tool_input: Value = serde_json::from_str(request["permission"]["tool_input_json"].as_str().unwrap()).unwrap();
    assert_eq!(tool_input["CommandLine"], COMMAND);
    assert_eq!(request["permission"]["options"], json!([]), "Antigravity 沒有 Claude 的選項");
    assert!(!hook.is_finished(), "還沒人回答前 hook 一直等");

    let reply = answer(&mut device, &request, json!({"decision": "allow_once"})).await;
    assert_eq!(reply["type"], "permission.answer.result", "{reply}");

    // agy 1.5.25 實測:`allow` 仍會跳 TUI 提示，`auto_approve` 才直接執行。
    assert_eq!(decision(&hook.await.unwrap()), json!({"decision": "auto_approve"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_from_the_phone_reaches_antigravity_with_the_reason() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let (hook, request) = open_request(&fixture, &mut device).await;

    let reply = answer(&mut device, &request, json!({"decision": "deny", "message": "  別刪外面的檔案  "})).await;

    assert_eq!(reply["type"], "permission.answer.result", "{reply}");
    assert_eq!(decision(&hook.await.unwrap()), json!({"decision": "deny", "reason": "別刪外面的檔案"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn deny_without_a_reason_uses_the_default_reason() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let (hook, request) = open_request(&fixture, &mut device).await;

    answer(&mut device, &request, json!({"decision": "deny"})).await;

    assert_eq!(
        decision(&hook.await.unwrap()),
        json!({"decision": "deny", "reason": "Denied from Purrdr on the phone"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_option_is_refused_and_the_request_keeps_waiting() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let (hook, request) = open_request(&fixture, &mut device).await;

    let refused = answer(&mut device, &request, json!({"decision": "claude_option", "option_index": 0})).await;

    assert_eq!(refused["type"], "error", "{refused}");
    assert_eq!(refused["code"], "invalid_message");
    assert!(!hook.is_finished());
    answer(&mut device, &request, json!({"decision": "allow_once"})).await;
    assert_eq!(decision(&hook.await.unwrap()), json!({"decision": "auto_approve"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_device_waiting_for_requests_the_hook_lets_antigravity_decide_at_once() {
    let fixture = Fixture::start().await;
    // 連上但沒訂閱請求的裝置不算在等。
    let mut idle = TestClient::connect(&fixture.service).await;
    idle.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;

    let run = run_hook(fixture.home.path(), Some("w1:p6"), fixture.input()).await;

    assert_no_decision(&run);
    assert!(run.elapsed < Duration::from_secs(5), "等了 {:?}", run.elapsed);
}

/// 唯讀裝置回答不了權限請求(`permission.answer` 是 x-write):它訂閱了也不能算「有人在等」,
/// 否則 Antigravity 的工具呼叫會被它擋住(等 24 小時,而且電腦上也不顯示提示)。
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_device_that_subscribes_does_not_hold_up_tool_calls() {
    let fixture = Fixture::start().await;
    let read_only = fixture.service.pair_device("唯讀手機", true);
    let mut device = TestClient::connect_with_token(&fixture.service, Some(&read_only.device_token)).await;
    device
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;
    let reply = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "requests-1"}))
        .await;
    assert_eq!(reply["type"], "agent_requests.subscribe.result", "唯讀裝置仍可看卡片:{reply}");

    let run = run_hook(fixture.home.path(), Some("w1:p6"), fixture.input()).await;

    assert_no_decision(&run);
    assert!(run.elapsed < Duration::from_secs(5), "等了 {:?}", run.elapsed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_only_wants_questions_does_not_hold_up_tool_calls() {
    let fixture = Fixture::start().await;
    let mut device = TestClient::connect(&fixture.service).await;
    device
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.58.0"}))
        .await;
    device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s1", "stream_id": "q", "kinds": ["question"]}))
        .await;

    let run = run_hook(fixture.home.path(), Some("w1:p6"), fixture.input()).await;

    assert_no_decision(&run);
    assert!(run.elapsed < Duration::from_secs(5), "等了 {:?}", run.elapsed);
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_last_waiting_device_leaves_the_hook_lets_antigravity_ask_in_the_terminal() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let (hook, _request) = open_request(&fixture, &mut device).await;

    drop(device);

    let run = tokio::time::timeout(Duration::from_secs(10), hook)
        .await
        .expect("裝置離開後 hook 要放手")
        .unwrap();
    assert_no_decision(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn unsubscribing_the_last_stream_also_lets_go() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let (hook, _request) = open_request(&fixture, &mut device).await;

    device
        .send(json!({"type": "agent_requests.unsubscribe", "request_id": "u1", "stream_id": "requests-1"}))
        .await;

    let run = tokio::time::timeout(Duration::from_secs(10), hook)
        .await
        .expect("取消訂閱後 hook 要放手")
        .unwrap();
    assert_no_decision(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_killed_by_escape_closes_its_request() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let mut child = hook_command(fixture.home.path(), Some("w1:p6")).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(fixture.input().as_bytes()).unwrap();
    drop(stdin);
    receive_of_type(&mut device, "agent_request.opened").await;

    // agy 1.5.25 實測:等 hook 時按 Esc 會中斷這一輪並結束 hook 程序。
    child.kill().unwrap();
    child.wait().unwrap();

    let closed = receive_of_type(&mut device, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn outside_herdr_or_without_a_service_the_hook_lets_go_at_once() {
    let fixture = Fixture::start().await;
    let _device = subscribed_device(&fixture.service).await;
    let elsewhere = tempfile::tempdir().unwrap();

    let outside_herdr = run_hook(fixture.home.path(), None, fixture.input()).await;
    let no_service = run_hook(elsewhere.path(), Some("w1:p6"), fixture.input()).await;
    let garbage = run_hook(fixture.home.path(), Some("w1:p6"), "{not json".to_owned()).await;

    for run in [&outside_herdr, &no_service, &garbage] {
        assert_no_decision(run);
        assert!(run.elapsed < Duration::from_secs(5), "等了 {:?}", run.elapsed);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transcript_outside_the_antigravity_brain_is_not_sent_to_the_phone() {
    let fixture = Fixture::start().await;
    let mut device = subscribed_device(&fixture.service).await;
    let outside = fixture.home.path().join("elsewhere/transcript_full.jsonl");

    let run = run_hook(fixture.home.path(), Some("w1:p6"), hook_input(&outside.to_string_lossy(), COMMAND)).await;

    assert_no_decision(&run);
    let pending = device
        .request(json!({"type": "agent_requests.subscribe", "request_id": "s2", "stream_id": "requests-2"}))
        .await;
    assert_eq!(pending["pending"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_goes_away_while_the_hook_waits_lets_go_quietly() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".purrdr/host-service");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("hook-token"), "token\n").unwrap();
    let dying = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    running_service::write(&state, dying.local_addr().unwrap().port()).unwrap();
    let closing = std::thread::spawn(move || {
        let connection = dying.incoming().next().unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        drop(connection);
    });
    let transcript = home.path().join(format!(".gemini/antigravity-cli/brain/{CONVERSATION}/transcript_full.jsonl"));

    let run = run_hook(home.path(), Some("w1:p6"), hook_input(&transcript.to_string_lossy(), "ls")).await;

    assert_no_decision(&run);
    assert!(run.elapsed < Duration::from_secs(8), "等了 {:?}", run.elapsed);
    closing.join().unwrap();
}

//! 登入 Shell(raychiutw/purrdr.host#208、ADR-0010):主機服務以 PTY 持有 Shell，app 只 attach／detach。
//! 以真的 PTY 執行 `/bin/sh`(乾淨環境，不讀任何使用者的設定檔)，從 `TestClient` 驗證。
#![cfg(unix)]

mod support;

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use purrdr_host_service::login_shell::{LoginShellOptions, ManualShellClock, ShellProgram};
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_login_shell};

fn hello(request_id: &str) -> Value {
    json!({"type": "hello", "request_id": request_id, "protocol_version": 1, "app_version": "0.58.0"})
}

/// 乾淨環境的 `/bin/sh`:不繼承主機服務的環境，不讀 `~/.profile` 之類的設定檔。
fn clean_sh(directory: &std::path::Path) -> ShellProgram {
    ShellProgram {
        program: "/bin/sh".into(),
        arguments: Vec::new(),
        environment: Some(vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("TERM".into(), "xterm".into()),
            ("PS1".into(), "$ ".into()),
            ("HOME".into(), directory.to_string_lossy().into_owned()),
        ]),
        directory: Some(directory.to_owned()),
    }
}

struct Harness {
    service: TestHostService,
    clock: ManualShellClock,
    _herdr: FakeHerdr,
    _directory: tempfile::TempDir,
}

async fn harness() -> Harness {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let directory = tempfile::tempdir().unwrap();
    let clock = ManualShellClock::default();
    let service = start_service_with_login_shell(
        herdr.socket.clone(),
        LoginShellOptions {
            program: Some(clean_sh(directory.path())),
            idle_timeout: Duration::from_secs(24 * 60 * 60),
            sweep_interval: Duration::from_millis(20),
            clock: clock.clock(),
        },
    )
    .await;
    Harness {
        service,
        clock,
        _herdr: herdr,
        _directory: directory,
    }
}

async fn connect(service: &TestHostService, token: &str) -> TestClient {
    let mut client = TestClient::connect_with_token(service, Some(token)).await;
    let welcome = client.request(hello("hello")).await;
    assert_eq!(welcome["type"], "welcome");
    client
}

/// 下一則回應:略過 attach 中的 shell 的輸出與結束通知(它們隨時可能穿插)。
async fn reply(client: &mut TestClient) -> Value {
    loop {
        let message = client.receive().await;
        if !matches!(message["type"].as_str(), Some("shell.output" | "shell.closed")) {
            return message;
        }
    }
}

async fn request(client: &mut TestClient, message: Value) -> Value {
    client.send(message).await;
    reply(client).await
}

async fn open(client: &mut TestClient, request_id: &str) -> String {
    let reply = request(client, json!({"type": "shell.open", "request_id": request_id, "columns": 80, "rows": 24})).await;
    assert_eq!(reply["type"], "shell.open.result", "{reply}");
    assert_eq!(reply["request_id"], request_id);
    reply["shell_id"].as_str().unwrap().to_owned()
}

async fn input(client: &mut TestClient, shell_id: &str, text: &str) {
    client
        .send(json!({"type": "shell.input", "shell_id": shell_id, "bytes": BASE64.encode(text)}))
        .await;
}

/// 收 `shell.output` 直到累積的內容含 `needle`;回傳累積的文字。
async fn output_until(client: &mut TestClient, shell_id: &str, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        let message = client.receive().await;
        if message["type"] == "shell.output" && message["shell_id"] == shell_id {
            text.push_str(&String::from_utf8_lossy(&BASE64.decode(message["bytes"].as_str().unwrap()).unwrap()));
        }
    }
    text
}

/// 送 `shell.attach`,收 attach.result、重播分塊與結束標記;回傳重播的文字。
async fn attach(client: &mut TestClient, request_id: &str, shell_id: &str) -> String {
    client
        .send(json!({"type": "shell.attach", "request_id": request_id, "shell_id": shell_id}))
        .await;
    // detach 前已排進佇列的輸出可能先到:略過。
    let result = reply(client).await;
    assert_eq!(result, json!({"type": "shell.attach.result", "request_id": request_id, "shell_id": shell_id}));
    let mut bytes = Vec::new();
    loop {
        let message = client.receive().await;
        match message["type"].as_str().unwrap() {
            "pane.terminal.replay.chunk" => {
                assert_eq!(message["request_id"], request_id);
                bytes.extend(BASE64.decode(message["bytes"].as_str().unwrap()).unwrap());
            }
            "pane.terminal.replay.end" => {
                assert_eq!(message["request_id"], request_id);
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            other => panic!("重播中收到 {other}:{message}"),
        }
    }
}

async fn list(client: &mut TestClient) -> Vec<Value> {
    let reply = request(client, json!({"type": "shell.list", "request_id": "list"})).await;
    assert_eq!(reply["type"], "shell.list.result", "{reply}");
    reply["shells"].as_array().unwrap().clone()
}

/// 輪詢到 `shell.list` 符合條件(閒置掃描在背景執行)。
async fn list_until(client: &mut TestClient, condition: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    for _ in 0..200 {
        let shells = list(client).await;
        if condition(&shells) {
            return shells;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("等 shell.list 符合條件逾時");
}

fn process_is_alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn pid_from(output: &str) -> String {
    let after = output.split("pid=").last().unwrap();
    after.chars().take_while(char::is_ascii_digit).collect()
}

fn audit_lines(service: &TestHostService) -> Vec<Value> {
    service.audit_log().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn shell_audit(service: &TestHostService) -> Vec<Value> {
    audit_lines(service).into_iter().filter(|line| line["event"] == "shell").collect()
}

#[tokio::test]
async fn welcome_declares_the_login_shell_feature() {
    let harness = harness().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client.request(hello("r1")).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("login_shell")), "{welcome}");
}

#[tokio::test]
async fn shell_runs_commands_keeps_output_while_detached_and_replays_on_attach() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;

    // 算式的結果(42)只會出現在輸出，不會在輸入的回顯裡。
    input(&mut client, &shell_id, "echo first-$((40+2))\n").await;
    output_until(&mut client, &shell_id, "first-42").await;

    // detach 之後 Shell 還在跑:背景工作稍後印出的內容累積在主機服務。
    input(&mut client, &shell_id, "(sleep 0.4; echo later-$((1+1))) &\n").await;
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;

    let replay = attach(&mut client, "r2", &shell_id).await;
    assert!(replay.contains("first-42"), "重播要有 detach 前的輸出:{replay:?}");
    assert!(replay.contains("later-2"), "重播要有 detach 期間累積的輸出:{replay:?}");

    // attach 之後新的輸出接續，輸入也通。
    input(&mut client, &shell_id, "echo again-$((3+4))\n").await;
    output_until(&mut client, &shell_id, "again-7").await;
}

#[tokio::test]
async fn shell_survives_the_connection_and_a_new_connection_of_the_same_device_replays_it() {
    let harness = harness().await;
    let mut first = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut first, "r1").await;
    input(&mut first, &shell_id, "echo before-$((5+5))\n").await;
    output_until(&mut first, &shell_id, "before-10").await;
    drop(first);

    let mut second = connect(&harness.service, &harness.service.device_token).await;
    let shells = list_until(&mut second, |shells| shells.len() == 1).await;
    assert_eq!(shells[0]["shell_id"], shell_id);
    let replay = attach(&mut second, "r2", &shell_id).await;
    assert!(replay.contains("before-10"), "{replay:?}");
}

#[tokio::test]
async fn a_device_can_hold_at_most_three_shells_and_the_limit_is_per_device() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let mut shell_ids = Vec::new();
    for index in 0..3 {
        shell_ids.push(open(&mut client, &format!("open{index}")).await);
    }

    let fourth = request(&mut client, json!({"type": "shell.open", "request_id": "r4", "columns": 80, "rows": 24})).await;
    assert_eq!(fourth["type"], "error");
    assert_eq!(fourth["code"], "shell_limit_reached");
    assert_eq!(fourth["request_id"], "r4");
    assert_eq!(list(&mut client).await.len(), 3);

    // 另一支裝置不受影響。
    let other = harness.service.pair_device("另一支手機", false);
    let mut other_client = connect(&harness.service, &other.device_token).await;
    open(&mut other_client, "o1").await;

    // 關掉一個就能再開。
    let closed = request(&mut client, json!({"type": "shell.close", "request_id": "c1", "shell_id": shell_ids[0]})).await;
    assert_eq!(closed, json!({"type": "shell.close.result", "request_id": "c1"}));
    list_until(&mut client, |shells| shells.len() == 2).await;
    open(&mut client, "r5").await;
}

#[tokio::test]
async fn other_devices_cannot_see_attach_write_to_or_close_a_shell() {
    let harness = harness().await;
    let mut owner = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut owner, "r1").await;
    input(&mut owner, &shell_id, "echo secret-$((6*7))\n").await;
    output_until(&mut owner, &shell_id, "secret-42").await;

    let other = harness.service.pair_device("另一支手機", false);
    let mut intruder = connect(&harness.service, &other.device_token).await;

    assert!(list(&mut intruder).await.is_empty(), "別的裝置看不到");
    intruder.send(json!({"type": "shell.attach", "request_id": "a1", "shell_id": shell_id})).await;
    let attach_reply = reply(&mut intruder).await;
    assert_eq!(
        (attach_reply["type"].as_str(), attach_reply["code"].as_str()),
        (Some("error"), Some("shell_not_found")),
        "{attach_reply}"
    );
    let close_reply = request(&mut intruder, json!({"type": "shell.close", "request_id": "c1", "shell_id": shell_id})).await;
    assert_eq!(close_reply["code"], "shell_not_found");
    // 輸入、resize、detach 沒有回應，也不能影響別人的 shell。
    input(&mut intruder, &shell_id, "echo injected-$((1+1))\n").await;
    intruder
        .send(json!({"type": "shell.resize", "shell_id": shell_id, "columns": 20, "rows": 5}))
        .await;
    intruder.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    // 回得來的下一則就是 list 的結果，中間沒有任何別的訊息。
    assert!(list(&mut intruder).await.is_empty());

    // 擁有者的 shell 沒被動到:還在、沒有被注入的指令、尺寸沒變。
    input(&mut owner, &shell_id, "echo owner-$((2+2))\n").await;
    let output = output_until(&mut owner, &shell_id, "owner-4").await;
    assert!(!output.contains("injected-2"), "{output:?}");
    let shells = list(&mut owner).await;
    assert_eq!((shells.len(), shells[0]["columns"].clone()), (1, json!(80)));
}

#[tokio::test]
async fn read_only_devices_cannot_open_a_shell() {
    let harness = harness().await;
    let read_only = harness.service.pair_device("借出的 iPad", true);
    let mut client = connect(&harness.service, &read_only.device_token).await;

    let reply = client
        .request(json!({"type": "shell.open", "request_id": "r1", "columns": 80, "rows": 24}))
        .await;

    assert_eq!(reply["type"], "error");
    assert_eq!(reply["code"], "read_only_device");
    assert!(list(&mut client).await.is_empty());
    assert!(shell_audit(&harness.service).is_empty(), "沒有開出任何 shell");
    let denied: Vec<Value> = audit_lines(&harness.service)
        .into_iter()
        .filter(|line| line["event"] == "write" && line["operation"] == "shell.open")
        .collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["allowed"], false);
}

#[tokio::test]
async fn a_detached_shell_ends_after_24_idle_hours_but_an_attached_one_does_not() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let attached = open(&mut client, "r1").await;
    let detached = open(&mut client, "r2").await;
    client.send(json!({"type": "shell.detach", "shell_id": detached})).await;
    // detach 生效(閒置從這一刻算起)之後才推進時鐘。
    list_until(&mut client, |shells| {
        shells.iter().any(|shell| shell["shell_id"] == detached && shell["attached"] == false)
    })
    .await;

    // 差一秒滿 24 小時:還在。
    harness.clock.advance(Duration::from_secs(24 * 60 * 60 - 1));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(list(&mut client).await.len(), 2);

    // 滿 24 小時:detach 的結束，attach 中的不動。
    harness.clock.advance(Duration::from_secs(2));
    let shells = list_until(&mut client, |shells| shells.len() == 1).await;
    assert_eq!(shells[0]["shell_id"], attached);
    let closed = shell_audit(&harness.service).into_iter().find(|line| line["action"] == "closed").unwrap();
    assert_eq!((closed["shell_id"].clone(), closed["reason"].clone()), (json!(detached), json!("idle")));

    // attach 中的再過很久也不結束。
    harness.clock.advance(Duration::from_secs(72 * 60 * 60));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(list(&mut client).await.len(), 1);
}

#[tokio::test]
async fn the_idle_clock_starts_when_the_last_device_detaches() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;

    // attach 了 23 小時才 detach:閒置從 detach 才開始算。
    harness.clock.advance(Duration::from_secs(23 * 60 * 60));
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    list_until(&mut client, |shells| shells.iter().all(|shell| shell["attached"] == false)).await;
    harness.clock.advance(Duration::from_secs(2 * 60 * 60));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(list(&mut client).await.len(), 1, "只閒置 2 小時");
    harness.clock.advance(Duration::from_secs(22 * 60 * 60));
    list_until(&mut client, |shells| shells.is_empty()).await;
}

#[tokio::test]
async fn closing_a_shell_terminates_its_process() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    input(&mut client, &shell_id, "echo pid=$$ x$((1+1))\n").await;
    let output = output_until(&mut client, &shell_id, " x2").await;
    let pid = pid_from(&output);
    assert!(process_is_alive(&pid), "pid {pid}");

    client.send(json!({"type": "shell.close", "request_id": "c1", "shell_id": shell_id})).await;
    // close.result 與 closed 的先後不一定。
    let (mut got_result, mut got_closed) = (false, false);
    while !(got_result && got_closed) {
        let message = client.receive().await;
        match message["type"].as_str().unwrap() {
            "shell.close.result" => got_result = true,
            "shell.closed" => {
                assert_eq!((message["shell_id"].clone(), message["reason"].clone()), (json!(shell_id), json!("closed")));
                got_closed = true;
            }
            _ => {}
        }
    }
    assert!(list(&mut client).await.is_empty());
    for _ in 0..100 {
        if !process_is_alive(&pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("shell.close 之後程序 {pid} 還活著");
}

#[tokio::test]
async fn a_shell_that_exits_by_itself_reports_its_exit_code_and_is_released() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;

    input(&mut client, &shell_id, "exit 3\n").await;

    loop {
        let message = client.receive().await;
        if message["type"] == "shell.closed" {
            assert_eq!((message["reason"].clone(), message["exit_code"].clone()), (json!("exited"), json!(3)));
            break;
        }
    }
    assert!(list(&mut client).await.is_empty());
    let closed = shell_audit(&harness.service).into_iter().find(|line| line["action"] == "closed").unwrap();
    assert_eq!(closed["reason"], "exited");
    // 名額釋放。
    open(&mut client, "r2").await;
}

#[tokio::test]
async fn all_shells_end_when_the_host_service_stops() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    input(&mut client, &shell_id, "echo pid=$$ x$((1+1))\n").await;
    let pid = pid_from(&output_until(&mut client, &shell_id, " x2").await);
    assert!(process_is_alive(&pid));

    let Harness { service, .. } = harness;
    drop(service);

    for _ in 0..100 {
        if !process_is_alive(&pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("主機服務結束後 shell 程序 {pid} 還活著");
}

#[tokio::test]
async fn audit_records_only_that_a_shell_opened_and_closed_never_its_content() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    input(&mut client, &shell_id, "echo audit-canary-$((8*8))\n").await;
    output_until(&mut client, &shell_id, "audit-canary-64").await;
    client
        .send(json!({"type": "shell.resize", "shell_id": shell_id, "columns": 100, "rows": 30}))
        .await;
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    attach(&mut client, "a1", &shell_id).await;
    request(&mut client, json!({"type": "shell.close", "request_id": "c1", "shell_id": shell_id})).await;
    list_until(&mut client, |shells| shells.is_empty()).await;
    // 稽核在 shell 被回收時寫入:等 closed 那一筆出現。
    for _ in 0..100 {
        if shell_audit(&harness.service).len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let device_id = harness.service.store().authenticate(&harness.service.device_token).unwrap().device_id;
    let events = shell_audit(&harness.service);
    assert_eq!(events.len(), 2, "只有開啟與關閉:{events:?}");
    assert_eq!(
        (events[0]["action"].clone(), events[0]["device_id"].clone(), events[0]["shell_id"].clone()),
        (json!("opened"), json!(device_id), json!(shell_id))
    );
    assert_eq!((events[1]["action"].clone(), events[1]["reason"].clone()), (json!("closed"), json!("closed")));
    // shell 的請求(open、attach、input、resize、close)不另外留下 write 紀錄，也沒有任何內容。
    let log = harness.service.audit_log();
    assert!(
        !log.contains("shell.input") && !log.contains("shell.attach") && !log.contains("shell.resize"),
        "{log}"
    );
    assert!(!harness.service.stored_files().contains("audit-canary"), "內容不落地");
}

#[tokio::test]
async fn shell_messages_before_hello_are_refused() {
    let harness = harness().await;
    let mut client = TestClient::connect(&harness.service).await;

    let reply = client
        .request(json!({"type": "shell.open", "request_id": "r1", "columns": 80, "rows": 24}))
        .await;

    assert_eq!(reply["code"], "handshake_required");
}

#[tokio::test]
async fn input_from_a_connection_that_is_not_attached_is_ignored() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    list_until(&mut client, |shells| shells.iter().all(|shell| shell["attached"] == false)).await;

    input(&mut client, &shell_id, "echo ignored-$((1+1))\n").await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    let replay = attach(&mut client, "r2", &shell_id).await;
    assert!(!replay.contains("ignored-2"), "沒有 attach 的連線不能寫輸入:{replay:?}");
}

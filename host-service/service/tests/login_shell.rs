//! 登入 Shell(raychiutw/purrdr.host#208、ADR-0010):主機服務以 PTY 持有 Shell，app 只 attach／detach。
//! 以真的 PTY 執行 `/bin/sh`(乾淨環境，不讀任何使用者的設定檔)，從 `TestClient` 驗證。
#![cfg(unix)]

use crate::support;
use crate::support::HANG_LIMIT;

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use purrdr_host_service::login_shell::{LoginShellOptions, ManualShellClock, ShellProgram};
use purrdr_host_service::work_signal::RootKind;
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
        if !matches!(message["type"].as_str(), Some("shell.output" | "shell.closed" | "shell.input_modes")) {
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
    attach_with_end(client, request_id, shell_id).await.0
}

/// 同 [`attach`],另回傳 `pane.terminal.replay.end`。
async fn attach_with_end(client: &mut TestClient, request_id: &str, shell_id: &str) -> (String, Value) {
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
                return (String::from_utf8_lossy(&bytes).into_owned(), message);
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
    let mut last = Vec::new();
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        let shells = list(client).await;
        if condition(&shells) {
            return shells;
        }
        last = shells;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("等 shell.list 符合條件逾時,最後一次:{last:?}");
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

    // 等背景工作的輸出累積進來:反覆 attach 看重播有沒有它(條件成立才往下,不靠 sleep 猜,#354)。
    let mut request = 0;
    let replay = loop {
        request += 1;
        let replay = attach(&mut client, &format!("r2-{request}"), &shell_id).await;
        if replay.contains("later-2") {
            break replay;
        }
        client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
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
    // 閒置從「最後一次輸出」算起:先等兩個 shell 的開頭輸出(提示字元)都到了,時鐘才不會在它們之前推進。
    input(&mut client, &attached, "echo ready-$((1+1))\n").await;
    output_until(&mut client, &attached, "ready-2").await;
    let detached = open(&mut client, "r2").await;
    input(&mut client, &detached, "echo ready-$((1+1))\n").await;
    output_until(&mut client, &detached, "ready-2").await;
    client.send(json!({"type": "shell.detach", "shell_id": detached})).await;
    // detach 生效(閒置從這一刻算起)之後才推進時鐘。
    list_until(&mut client, |shells| {
        shells.iter().any(|shell| shell["shell_id"] == detached && shell["attached"] == false)
    })
    .await;

    // 差一秒滿 24 小時:還在。
    harness.clock.advance(Duration::from_secs(24 * 60 * 60 - 1));
    assert_eq!(list(&mut client).await.len(), 2);

    // 滿 24 小時:detach 的結束，attach 中的不動。
    harness.clock.advance(Duration::from_secs(2));
    let shells = list_until(&mut client, |shells| shells.len() == 1).await;
    assert_eq!(shells[0]["shell_id"], attached);
    let closed = shell_audit(&harness.service).into_iter().find(|line| line["action"] == "closed").unwrap();
    assert_eq!((closed["shell_id"].clone(), closed["reason"].clone()), (json!(detached), json!("idle")));

    // attach 中的再過很久也不結束。
    harness.clock.advance(Duration::from_secs(72 * 60 * 60));
    assert_eq!(list(&mut client).await.len(), 1);
}

/// 沒人 attach 但還在輸出的長指令不能被收:閒置要「沒人 attach 且 24 小時沒有輸出」,有輸出就重新計時。
#[tokio::test]
async fn a_detached_shell_that_keeps_producing_output_is_not_reaped_until_it_has_been_silent_for_24_hours() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    // 約 5 秒的輸出(每 50ms 一行),之後就安靜;最後印一個結尾標記(慢的 CI 機器上不能靠固定的 sleep 猜它跑完沒)。
    input(
        &mut client,
        &shell_id,
        "(i=0; while [ $i -lt 100 ]; do echo tick; i=$((i+1)); sleep 0.05; done; echo fin-$((1+1))) &\n",
    )
    .await;
    output_until(&mut client, &shell_id, "tick").await;
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    list_until(&mut client, |shells| shells.iter().all(|shell| shell["attached"] == false)).await;

    // 輸出期間時鐘走了 32 小時(每步 8 小時):從 detach 算已超過 24 小時,但每一步之間都有輸出,不能收。
    // 每一步推進後等「推進之後才開始處理的輸出分塊」(基準之後完成第 2 筆:第 1 筆可能是跨過推進的分塊),輸出才真的重新計了閒置(#354)。
    let signal = harness.service.work_signal();
    for _ in 0..4 {
        harness.clock.advance(Duration::from_secs(8 * 60 * 60));
        let baseline = signal.finished(RootKind::ShellOutput);
        signal.reached(RootKind::ShellOutput, baseline + 2).await;
        assert_eq!(list(&mut client).await.len(), 1, "還在輸出的 shell 被收了");
    }

    // 輸出結束之後安靜滿 24 小時才收:背景指令最後印一個結尾標記;重播裡看得到它,代表前面的輸出都處理過了。
    // (attach 再 detach 會讓閒置從現在重算,所以先等標記、再推進時鐘。)
    let mut request = 0;
    loop {
        request += 1;
        let replay = attach(&mut client, &format!("fin-{request}"), &shell_id).await;
        client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
        if replay.contains("fin-2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    list_until(&mut client, |shells| shells.iter().all(|shell| shell["attached"] == false)).await;
    harness.clock.advance(Duration::from_secs(24 * 60 * 60 - 1));
    assert_eq!(list(&mut client).await.len(), 1, "安靜只差一秒滿 24 小時");
    harness.clock.advance(Duration::from_secs(2));
    list_until(&mut client, |shells| shells.is_empty()).await;
    assert_eq!(closed_reason(&harness.service, &shell_id).await, json!("idle"));
}

#[tokio::test]
async fn the_idle_clock_starts_when_the_last_device_detaches() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    // 開頭輸出(提示字元)先到,時鐘才推進:輸出也會重新計閒置。
    input(&mut client, &shell_id, "echo ready-$((1+1))\n").await;
    output_until(&mut client, &shell_id, "ready-2").await;

    // attach 了 23 小時才 detach:閒置從 detach 才開始算。
    harness.clock.advance(Duration::from_secs(23 * 60 * 60));
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    list_until(&mut client, |shells| shells.iter().all(|shell| shell["attached"] == false)).await;
    harness.clock.advance(Duration::from_secs(2 * 60 * 60));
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
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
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

/// 結束 shell 要連它的後代程序一起結束:前景的長指令、背景工作、`nohup` 與 `disown` 的工作(它們不理 SIGHUP)都不能留下。
#[tokio::test]
async fn closing_a_shell_also_terminates_its_descendants_including_nohup_and_disowned_jobs() {
    /// 測試失敗時也不留下 sleep 程序。
    struct Cleanup(Vec<String>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for pid in &self.0 {
                let _ = std::process::Command::new("kill")
                    .args(["-9", pid])
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }

    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    // 四種後代:背景工作、nohup 背景工作、disown 的背景工作、子 shell 裡的 sleep(獨特的秒數只是為了好辨認)。
    input(&mut client, &shell_id, "sleep 7301 & echo bg=$! x$((1+1))\n").await;
    let background = pid_after(&output_until(&mut client, &shell_id, " x2").await, "bg=");
    input(&mut client, &shell_id, "nohup sleep 7302 >/dev/null 2>&1 & echo nh=$! x$((2+2))\n").await;
    let nohup = pid_after(&output_until(&mut client, &shell_id, " x4").await, "nh=");
    input(&mut client, &shell_id, "sleep 7303 & disown; echo dw=$! x$((3+3))\n").await;
    let disowned = pid_after(&output_until(&mut client, &shell_id, " x6").await, "dw=");
    input(&mut client, &shell_id, "(sleep 7304 & echo sub=$! x$((4+4))) \n").await;
    let sub = pid_after(&output_until(&mut client, &shell_id, " x8").await, "sub=");
    let descendants = vec![background, nohup, disowned, sub];
    let labels = ["背景工作", "nohup", "disown", "子 shell"];
    let _cleanup = Cleanup(descendants.clone());
    for pid in &descendants {
        assert!(process_is_alive(pid), "{pid} 應該在跑");
    }

    request(&mut client, json!({"type": "shell.close", "request_id": "c1", "shell_id": shell_id})).await;

    for (pid, label) in descendants.iter().zip(labels) {
        let give_up_at = std::time::Instant::now() + HANG_LIMIT;
        while std::time::Instant::now() < give_up_at {
            if !process_is_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!process_is_alive(pid), "shell.close 之後後代程序({label}){pid} 還活著");
    }
}

/// Shell 自己結束(`exit`)時,握著 PTY 的背景工作與 `nohup` 工作也要一起清掉(#208):
/// 它們不死,讀取執行緒拿不到 EOF,會一直握著 session(master fd 與終端機模型),反覆開關就累積洩漏。
#[tokio::test]
async fn a_shell_that_exits_by_itself_also_terminates_the_jobs_still_holding_its_terminal() {
    struct Cleanup(Vec<String>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for pid in &self.0 {
                let _ = std::process::Command::new("kill")
                    .args(["-9", pid])
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }

    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    input(&mut client, &shell_id, "sleep 7311 & echo bg=$! x$((1+1))\n").await;
    let background = pid_after(&output_until(&mut client, &shell_id, " x2").await, "bg=");
    input(&mut client, &shell_id, "nohup sleep 7312 >/dev/null 2>&1 & echo nh=$! x$((2+2))\n").await;
    let nohup = pid_after(&output_until(&mut client, &shell_id, " x4").await, "nh=");
    let jobs = vec![background, nohup];
    let _cleanup = Cleanup(jobs.clone());
    for pid in &jobs {
        assert!(process_is_alive(pid), "{pid} 應該在跑");
    }

    // 主機服務定期(有活動才)記下 Shell 的後代。等「從現在起才開始的」兩輪記錄做完(第 1 筆可能是跨過現在的一輪):
    // 此時活動已經變過、後代已經記下,貼近真實操作(人不會在啟動背景工作的同一瞬間就 exit),也不靠 sleep 猜(#354)。
    let signal = harness.service.work_signal();
    let baseline = signal.finished(RootKind::ShellTrack);
    signal.reached(RootKind::ShellTrack, baseline + 2).await;
    input(&mut client, &shell_id, "exit 0\n").await;

    for (pid, label) in jobs.iter().zip(["背景工作", "nohup"]) {
        let give_up_at = std::time::Instant::now() + HANG_LIMIT;
        while std::time::Instant::now() < give_up_at {
            if !process_is_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!process_is_alive(pid), "shell 自己結束之後,握著終端機的{label} {pid} 還活著");
    }
}

fn pid_after(output: &str, marker: &str) -> String {
    let after = output.split(marker).last().unwrap();
    after.chars().take_while(char::is_ascii_digit).collect()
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

    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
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
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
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

    // 之後 attach 再送一個標記:shell 依序執行,標記的輸出出現時,先前若被接受的輸入一定已經執行過了(不靠 sleep,#354)。
    attach(&mut client, "r2", &shell_id).await;
    input(&mut client, &shell_id, "echo marker-$((5+5))\n").await;
    output_until(&mut client, &shell_id, "marker-10").await;
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;
    let replay = attach(&mut client, "r3", &shell_id).await;
    assert!(!replay.contains("ignored-2"), "沒有 attach 的連線不能寫輸入:{replay:?}");
}

// ---- 輸入模式(raychiutw/purrdr.host#209) ----

/// 收訊息直到這個 shell 的 `shell.input_modes`;回傳它。
async fn next_input_modes(client: &mut TestClient, shell_id: &str) -> Value {
    loop {
        let message = client.receive().await;
        if message["type"] == "shell.input_modes" && message["shell_id"] == shell_id {
            return message;
        }
    }
}

#[tokio::test]
async fn welcome_declares_the_shell_input_modes_feature() {
    let harness = harness().await;
    let mut client = TestClient::connect(&harness.service).await;

    let welcome = client.request(hello("r1")).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("shell_input_modes")), "{welcome}");
}

#[tokio::test]
async fn a_program_switching_decckm_and_kitty_keyboard_pushes_the_new_input_modes() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;

    // 輸入的回顯是 `\033` 這幾個字元;只有 printf 的輸出才是真的控制序列。
    input(&mut client, &shell_id, "printf '\\033[?1h\\033[>5u\\033[?2004h'\n").await;
    let modes = next_input_modes(&mut client, &shell_id).await;
    assert_eq!(
        modes,
        json!({
            "type": "shell.input_modes", "shell_id": shell_id,
            "application_cursor": true, "application_keypad": false, "kitty_keyboard_flags": 5,
            "bracketed_paste": true, "mouse_mode": "none", "mouse_encoding": "default",
            "focus_reporting": false, "alternate_scroll": true, "alt_screen": false,
        })
    );

    // 程式還原模式(DECCKM 關、Kitty 旗標 pop):再推一次。
    input(&mut client, &shell_id, "printf '\\033[?1l\\033[<u\\033[?2004l'\n").await;
    let modes = next_input_modes(&mut client, &shell_id).await;
    assert_eq!(
        (modes["application_cursor"].clone(), modes["kitty_keyboard_flags"].clone()),
        (json!(false), json!(0))
    );
    assert_eq!(modes["bracketed_paste"], false);
}

#[tokio::test]
async fn output_that_does_not_change_any_mode_pushes_nothing() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;

    input(&mut client, &shell_id, "printf '\\033[?1h'; echo set-$((1+1))\n").await;
    next_input_modes(&mut client, &shell_id).await;
    // 已經是 application cursor:再設一次與一般輸出都不推。
    input(&mut client, &shell_id, "printf '\\033[?1h'; echo again-$((2+2))\n").await;
    // 之後再送一個標記:模式事件與輸出在同一個臨界區送出，標記之前的事件一定已經到了。
    input(&mut client, &shell_id, "echo end-$((3+3))\n").await;
    let mut seen = Vec::new();
    let mut text = String::new();
    while !text.contains("end-6") {
        let message = client.receive().await;
        seen.push(message["type"].as_str().unwrap().to_owned());
        if message["type"] == "shell.output" {
            text.push_str(&String::from_utf8_lossy(&BASE64.decode(message["bytes"].as_str().unwrap()).unwrap()));
        }
    }
    assert!(text.contains("again-4"), "{text:?}");
    assert!(!seen.iter().any(|kind| kind == "shell.input_modes"), "模式沒變不推:{seen:?}");
}

#[tokio::test]
async fn attach_replays_the_current_input_modes_including_kitty_keyboard_flags() {
    let harness = harness().await;
    let mut client = connect(&harness.service, &harness.service.device_token).await;
    let shell_id = open(&mut client, "r1").await;
    input(&mut client, &shell_id, "printf '\\033[?1h\\033[>3u'\n").await;
    next_input_modes(&mut client, &shell_id).await;
    client.send(json!({"type": "shell.detach", "shell_id": shell_id})).await;

    let (replay, end) = attach_with_end(&mut client, "r2", &shell_id).await;

    assert_eq!(end["application_cursor"], true, "{end}");
    assert_eq!(end["kitty_keyboard_flags"], 3, "{end}");
    let modes_tail = &replay[replay.rfind("\x1b[0m").unwrap()..];
    assert!(modes_tail.contains("\x1b[?1h"), "{modes_tail:?}");
    assert!(modes_tail.contains("\x1b[>3u"), "重播要以 push 還原 Kitty 鍵盤旗標:{modes_tail:?}");
}

// ---- 撤銷即結束該裝置的 Shell(review 發現;使用者決定) ----

/// 為 `token` 的裝置開一個 shell,回傳 (連線, shell_id, pid)。
async fn shell_with_pid(service: &TestHostService, token: &str) -> (TestClient, String, String) {
    let mut client = connect(service, token).await;
    let shell_id = open(&mut client, "r1").await;
    input(&mut client, &shell_id, "echo pid=$$ x$((1+1))\n").await;
    let pid = pid_from(&output_until(&mut client, &shell_id, " x2").await);
    assert!(process_is_alive(&pid), "pid {pid}");
    (client, shell_id, pid)
}

async fn wait_until_dead(pid: &str) {
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if !process_is_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("撤銷之後 shell 程序 {pid} 還活著");
}

/// 稽核裡這個 shell 的 closed 紀錄的原因(等它寫入)。
async fn closed_reason(service: &TestHostService, shell_id: &str) -> Value {
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if let Some(line) = shell_audit(service)
            .into_iter()
            .find(|line| line["action"] == "closed" && line["shell_id"] == shell_id)
        {
            return line["reason"].clone();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("稽核沒有 {shell_id} 的 closed 紀錄");
}

#[tokio::test]
async fn device_revoke_self_ends_all_of_its_shells() {
    let harness = harness().await;
    let victim = harness.service.pair_device("要撤銷的手機", false);
    let (mut client, shell_id, pid) = shell_with_pid(&harness.service, &victim.device_token).await;
    let bystander = harness.service.pair_device("旁人的手機", false);
    let (_bystander_client, _, bystander_pid) = shell_with_pid(&harness.service, &bystander.device_token).await;

    let reply = request(&mut client, json!({"type": "device.revoke_self", "request_id": "rv"})).await;
    assert_eq!(reply["type"], "device.revoke_self.result", "{reply}");

    wait_until_dead(&pid).await;
    assert_eq!(closed_reason(&harness.service, &shell_id).await, json!("device_revoked"));
    assert!(process_is_alive(&bystander_pid), "別支裝置的 shell 不受影響");
}

#[tokio::test]
async fn revoking_over_https_ends_all_of_its_shells() {
    let harness = harness().await;
    let victim = harness.service.pair_device("要撤銷的手機", false);
    let (_client, shell_id, pid) = shell_with_pid(&harness.service, &victim.device_token).await;

    let (status, _) = support::http_request(&harness.service, "POST", "/v1/revoke", Some(&victim.device_token), None).await;

    assert_eq!(status, 204);
    wait_until_dead(&pid).await;
    assert_eq!(closed_reason(&harness.service, &shell_id).await, json!("device_revoked"));
}

#[tokio::test]
async fn revoking_from_another_device_ends_all_of_its_shells() {
    let harness = harness().await;
    let victim = harness.service.pair_device("遺失的手機", false);
    let (_client, shell_id, pid) = shell_with_pid(&harness.service, &victim.device_token).await;
    let mut requester = connect(&harness.service, &harness.service.device_token).await;

    let reply = request(
        &mut requester,
        json!({"type": "devices.revoke", "request_id": "rv", "device_id": victim.device.device_id}),
    )
    .await;
    assert_eq!(reply["type"], "devices.revoke.result", "{reply}");

    wait_until_dead(&pid).await;
    assert_eq!(closed_reason(&harness.service, &shell_id).await, json!("device_revoked"));
}

/// 主機上的 `purrdr revoke` 是另一個程序、只改裝置檔;裝置沒有連線時也沒有連線層能發現,由主機服務自己定期核對。
#[tokio::test]
async fn revoking_from_the_host_command_line_ends_the_shells_of_a_disconnected_device() {
    let harness = harness().await;
    let victim = harness.service.pair_device("遺失的手機", false);
    let (client, shell_id, pid) = shell_with_pid(&harness.service, &victim.device_token).await;
    drop(client);

    harness.service.store().revoke(&victim.device.device_id, std::time::SystemTime::now()).unwrap();

    wait_until_dead(&pid).await;
    assert_eq!(closed_reason(&harness.service, &shell_id).await, json!("device_revoked"));
}

/// 撤銷與下一個按鍵之間沒有空窗:裝置檔一改，連一個 byte 都進不了 PTY(不等連線層、不等定期核對)。
#[tokio::test]
async fn once_the_device_is_no_longer_authorized_not_a_single_byte_reaches_the_pty() {
    use purrdr_host_service::audit_log::AuditLog;
    use purrdr_host_service::login_shell::LoginShells;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let shells = LoginShells::start(
        LoginShellOptions {
            program: Some(clean_sh(directory.path())),
            idle_timeout: Duration::from_secs(24 * 60 * 60),
            // 定期核對不在這個測試的範圍:要證明的是每次輸入自己的核對。
            sweep_interval: Duration::from_secs(3600),
            clock: ManualShellClock::default().clock(),
        },
        AuditLog::new(directory.path()),
        None,
        Default::default(),
    );
    let authorized = Arc::new(AtomicBool::new(true));
    let check = authorized.clone();
    shells.set_device_check(Arc::new(move |_| check.load(Ordering::SeqCst)));
    let attachment = shells.open("device", 80, 24).unwrap();
    let shell_id = attachment.shell_id.clone();
    shells.input("device", &shell_id, b"touch before\n".to_vec()).unwrap();
    let give_up_at = std::time::Instant::now() + HANG_LIMIT;
    while std::time::Instant::now() < give_up_at {
        if directory.path().join("before").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(directory.path().join("before").exists(), "授權時輸入要通");

    authorized.store(false, Ordering::SeqCst);

    assert!(shells.input("device", &shell_id, b"touch after\n".to_vec()).is_err());
    assert!(shells.attach("device", &shell_id, None).is_err());
    assert!(shells.open("device", 80, 24).is_err());
    // `input` 已同步回錯誤:輸入沒有寫進 PTY,不必再等 shell 反應(#354)。
    assert!(!directory.path().join("after").exists(), "撤銷之後的輸入不能進 PTY");
    assert!(shells.list("device").is_empty(), "核對失敗的同時結束它的 shell");
    shells.shutdown();
}

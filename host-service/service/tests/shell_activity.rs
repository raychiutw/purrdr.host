//! 非 Agent 指令顯示工作中／閒置(raychiutw/purrdr.host#203,0.58.0 起)：
//! 觀察者定期以 herdr `pane.process_info` 查純終端機(shell)Pane 的前景程序群組，
//! 前景不是 shell 自己就是 working，回到 shell 是 idle，結果放在 `agents.list` 的 `panes[].shell_activity`;
//! 指令跑完(忙過夠久)時沿用既有的 `done` 推播。
//!
//! 回應取自真的 herdr 0.9.5(`fixtures/herdr-0.9.5/pane.process_info.*.ndjson`):
//! shell 是自己程序群組的組長，所以 `foreground_process_group_id == shell_pid` 是閒置，不相等是有指令在前景。

use crate::support;
use crate::support::HANG_LIMIT;

use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::work_signal::RootKind;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_observer};

fn options() -> ObserverOptions {
    ObserverOptions {
        reconnect_initial: Duration::from_millis(20),
        reconnect_maximum: Duration::from_millis(80),
        shell_check_interval: Duration::from_millis(30),
        // 不讓畫面指紋／提醒的檢查干擾這裡的請求計數。
        screen_check_interval: Duration::from_secs(3600),
        stuck_after: Duration::from_secs(3600),
        reminder_after: Duration::from_secs(3600),
        screen_pacing: Default::default(),
    }
}

/// 全是 shell Pane 的 snapshot(w1:p1..p4)。
async fn herdr_with_shell_panes(process_info: Value) -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.split.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("pane.process_info", process_info),
    ])
    .await
}

fn busy() -> Value {
    recorded("pane.process_info.busy.ndjson")
}

fn idle() -> Value {
    recorded("pane.process_info.idle.ndjson")
}

async fn connect(service: &TestHostService) -> TestClient {
    let mut client = TestClient::connect(service).await;
    client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
    client
}

/// agents.list 回應裡每個 Pane 的 shell_activity(依 pane id)。
async fn activities(client: &mut TestClient) -> Vec<(String, Option<String>)> {
    let reply = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
    reply["panes"]
        .as_array()
        .unwrap_or_else(|| panic!("沒有 panes:{reply}"))
        .iter()
        .map(|pane| (pane["pane_id"].as_str().unwrap().to_owned(), pane["shell_activity"].as_str().map(str::to_owned)))
        .collect()
}

async fn wait_for_activity(client: &mut TestClient, wanted: Option<&str>) {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    loop {
        let current = activities(client).await;
        if current.iter().all(|(_, activity)| activity.as_deref() == wanted) {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "等不到 shell_activity {wanted:?}:{current:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn process_info_requests(herdr: &FakeHerdr) -> Vec<Value> {
    herdr
        .requests()
        .into_iter()
        .filter(|request| request["method"] == "pane.process_info")
        .collect()
}

#[tokio::test]
async fn a_shell_pane_is_working_while_a_command_runs_and_idle_when_back_at_the_prompt() {
    let herdr = herdr_with_shell_panes(busy()).await;
    let service = start_service_with_observer(herdr.socket.clone(), None, None, options()).await;
    let mut client = connect(&service).await;

    wait_for_activity(&mut client, Some("working")).await;
    herdr.set_reply("pane.process_info", idle());
    wait_for_activity(&mut client, Some("idle")).await;
    herdr.set_reply("pane.process_info", busy());
    wait_for_activity(&mut client, Some("working")).await;

    // 問的是 shell Pane 自己(帶 pane_id)。
    let asked: Vec<String> = process_info_requests(&herdr)
        .iter()
        .map(|request| request["params"]["pane_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert!(
        asked.iter().all(|pane| ["w1:p1", "w1:p2", "w1:p3", "w1:p4"].contains(&pane.as_str())),
        "{asked:?}"
    );
}

#[tokio::test]
async fn panes_with_an_agent_are_not_queried_and_carry_no_shell_activity() {
    // session.snapshot.ndjson:w1:p6、w1:pA、w1:pB 有 Agent,只有 w2:p1 是 shell。
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("pane.process_info", busy()),
    ])
    .await;
    let service = start_service_with_observer(herdr.socket.clone(), None, None, options()).await;
    let mut client = connect(&service).await;

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    loop {
        let current = activities(&mut client).await;
        if current.iter().any(|(_, activity)| activity.is_some()) {
            let working: Vec<&str> = current
                .iter()
                .filter(|(_, activity)| activity.is_some())
                .map(|(pane, _)| pane.as_str())
                .collect();
            assert_eq!(working, vec!["w2:p1"], "{current:?}");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "等不到 w2:p1 的 shell_activity");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for request in process_info_requests(&herdr) {
        assert_eq!(request["params"]["pane_id"], "w2:p1", "有 Agent 的 Pane 不該查:{request}");
    }
}

#[tokio::test]
async fn nothing_is_queried_while_there_is_no_shell_pane() {
    // 拿掉唯一的 shell Pane(w2:p1),只剩有 Agent 的 Pane。
    let mut snapshot = recorded("session.snapshot.ndjson");
    snapshot["result"]["snapshot"]["panes"]
        .as_array_mut()
        .unwrap()
        .retain(|pane| pane["pane_id"] != "w2:p1");
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", snapshot),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("pane.process_info", busy()),
    ])
    .await;
    let _service = start_service_with_observer(herdr.socket.clone(), None, None, options()).await;
    herdr.wait_until(|herdr| herdr.open_subscriptions() == 1).await;
    _service.observer_subscribed().await;

    // 等觀察者至少又讀了幾次 snapshot(每個檢查週期讀一次)之後才能說「沒有查」。
    herdr
        .wait_until(|herdr| herdr.methods().iter().filter(|method| *method == "session.snapshot").count() >= 4)
        .await;

    assert!(
        process_info_requests(&herdr).is_empty(),
        "沒有 shell Pane 不該查 pane.process_info:{:?}",
        herdr.methods()
    );
}

// 停住時鐘:只有 `advance` 讓時間走,herdr 的真實 socket 多慢都不影響輪數(#354)。
#[tokio::test]
async fn the_query_rate_is_bounded_by_the_check_interval() {
    let herdr = herdr_with_shell_panes(busy()).await;
    let interval = Duration::from_secs(60);
    let options = ObserverOptions {
        shell_check_interval: interval,
        ..options()
    };
    let service = start_service_with_observer(herdr.socket.clone(), None, None, options).await;
    service.observer_subscribed().await;
    let signal = service.work_signal();
    let _frozen = support::FrozenClock::freeze();

    let margin = Duration::from_millis(10);
    for round in 1..=5 {
        if round > 1 {
            tokio::time::advance(interval - margin).await;
            support::settle().await;
            assert_eq!(
                (signal.finished(RootKind::ShellCheck), signal.in_flight(RootKind::ShellCheck)),
                (round - 1, 0),
                "間隔還沒到就查了"
            );
            tokio::time::advance(margin * 2).await;
        } else {
            tokio::time::advance(interval + margin).await;
        }
        signal.settled(RootKind::ShellCheck, round).await;

        // 4 個 shell Pane,每輪每個 Pane 問一次。
        assert_eq!(process_info_requests(&herdr).len() as u64, 4 * round);
    }
}

#[tokio::test]
async fn an_unreadable_foreground_leaves_the_activity_unknown() {
    // herdr 沒回前景程序群組(例如拿不到 tty)時不猜。
    let reply = json!({"result": {"type": "pane_process_info", "process_info": {"pane_id": "w1:p1", "foreground_processes": []}}});
    let herdr = herdr_with_shell_panes(reply).await;
    let service = start_service_with_observer(herdr.socket.clone(), None, None, options()).await;
    let mut client = connect(&service).await;
    herdr.wait_until(|herdr| !process_info_requests(herdr).is_empty()).await;

    wait_for_activity(&mut client, None).await;
}

#[tokio::test]
async fn welcome_announces_the_shell_activity_feature() {
    let herdr = herdr_with_shell_panes(idle()).await;
    let service = start_service_with_observer(herdr.socket.clone(), None, None, options()).await;
    let mut client = TestClient::connect(&service).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;

    let features = welcome["features"].as_array().unwrap();
    assert!(features.iter().any(|feature| feature == "shell_activity"), "{welcome}");
}

#[cfg(unix)]
mod done_push {
    use super::*;
    use crate::install_support::push_backend::FakePushBackend;
    use purrdr_host_service::herdr_cli::HerdrCli;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use support::start_service_with_observer_and_cli;
    use tempfile::TempDir;

    const PHONE_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    /// 沒裝外掛的假 herdr CLI:主機服務才會自己送推播。
    fn cli_without_plugin(directory: &Path) -> HerdrCli {
        let script = directory.join("fake-herdr");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"id\":\"cli:plugin\",\"result\":{\"plugins\":[],\"type\":\"plugin_list\"}}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        HerdrCli::at_path(script, Vec::new())
    }

    fn pair(home: &Path, endpoint: &str) {
        let directory = home.join(".purrdr").join("push-phone");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("pairing"), format!("purrdr-push 1\nendpoint={endpoint}\nkey={PHONE_KEY}\n")).unwrap();
    }

    fn done_bodies(backend: &FakePushBackend) -> Vec<Value> {
        backend.bodies().into_iter().filter(|body| body["status"] == "done").collect()
    }

    async fn start(home: &TempDir, tools: &TempDir, backend: &FakePushBackend, herdr: &FakeHerdr) -> TestHostService {
        pair(home.path(), &backend.endpoint());
        let service = start_service_with_observer_and_cli(
            herdr.socket.clone(),
            cli_without_plugin(tools.path()),
            None,
            Some(home.path().to_owned()),
            options(),
        )
        .await;
        herdr.wait_until(|herdr| herdr.open_subscriptions() == 1).await;
        service.observer_subscribed().await;
        service
    }

    /// 等觀察者對 shell Pane 至少又查了 `more` 次。
    async fn after_more_queries(herdr: &FakeHerdr, more: usize) {
        let before = process_info_requests(herdr).len();
        herdr.wait_until(|herdr| process_info_requests(herdr).len() >= before + more).await;
    }

    #[tokio::test]
    async fn a_command_that_ran_a_while_sends_the_existing_done_push_when_it_finishes() {
        let (home, tools, backend) = (TempDir::new().unwrap(), TempDir::new().unwrap(), FakePushBackend::start());
        let herdr = herdr_with_shell_panes(busy()).await;
        let _service = start(&home, &tools, &backend, &herdr).await;

        // 忙了好幾輪、還沒結束:不推播。
        after_more_queries(&herdr, 4 * 6).await;
        assert!(done_bodies(&backend).is_empty(), "指令還在跑不該推:{:?}", backend.bodies());

        herdr.set_reply("pane.process_info", idle());
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while done_bodies(&backend).len() < 4 {
            assert!(tokio::time::Instant::now() < deadline, "等不到 done 推播:{:?}", backend.bodies());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        after_more_queries(&herdr, 4 * 3).await;

        let bodies = done_bodies(&backend);
        // 每個 Pane 這一輪只推一次;形狀同 Agent 的 done(密鑰、workspace 名稱、狀態、pane id)。
        for pane in ["w1:p1", "w1:p2", "w1:p3", "w1:p4"] {
            assert_eq!(bodies.iter().filter(|body| body["pane"] == pane).count(), 1, "{bodies:?}");
        }
        assert!(bodies.iter().all(|body| body["key"] == PHONE_KEY && body["workspace"] == "demo"), "{bodies:?}");
    }

    /// 關了 shell_done 的裝置收不到 shell 指令完成推播,其他裝置照收(raychiutw/purrdr.host#246)。
    #[tokio::test]
    async fn a_device_with_shell_done_off_gets_no_shell_completion_push_while_others_do() {
        const WATCH_KEY: &str = "3333333333333333333333333333333333333333333333333333333333333333";
        let (home, tools, backend) = (TempDir::new().unwrap(), TempDir::new().unwrap(), FakePushBackend::start());
        let watch = home.path().join(".purrdr").join("push-watch");
        std::fs::create_dir_all(&watch).unwrap();
        std::fs::write(
            watch.join("pairing"),
            format!("purrdr-push 1\nendpoint={}\nkey={WATCH_KEY}\nshell_done=off\n", backend.endpoint()),
        )
        .unwrap();
        let herdr = herdr_with_shell_panes(busy()).await;
        let _service = start(&home, &tools, &backend, &herdr).await;

        after_more_queries(&herdr, 4 * 6).await;
        herdr.set_reply("pane.process_info", idle());
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while done_bodies(&backend).iter().filter(|body| body["key"] == PHONE_KEY).count() < 4 {
            assert!(tokio::time::Instant::now() < deadline, "等不到 done 推播:{:?}", backend.bodies());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        after_more_queries(&herdr, 4 * 3).await;

        let bodies = done_bodies(&backend);
        assert!(bodies.iter().all(|body| body["key"] != WATCH_KEY), "關了的裝置不該收到:{bodies:?}");
    }

    #[tokio::test]
    async fn a_brief_command_does_not_push() {
        let (home, tools, backend) = (TempDir::new().unwrap(), TempDir::new().unwrap(), FakePushBackend::start());
        let herdr = herdr_with_shell_panes(idle()).await;
        let _service = start(&home, &tools, &backend, &herdr).await;

        // 只被看到忙一輪就回到閒置(像 ls)。
        herdr.reply_once("pane.process_info", busy());
        herdr.reply_once("pane.process_info", busy());
        herdr.reply_once("pane.process_info", busy());
        herdr.reply_once("pane.process_info", busy());
        after_more_queries(&herdr, 4 * 6).await;

        assert!(done_bodies(&backend).is_empty(), "一閃而過的指令不該推:{:?}", backend.bodies());
    }
}

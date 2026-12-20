//! Claude 方案用量走 API(raychiutw/purrdr.host#141,ADR-0023):`usage.claude` 由主機服務短暫執行 claude 的
//! stream-json 控制介面，只送 `initialize` 與 `get_usage`。
//!
//! 假的 claude 就是這支測試執行檔本身(`fake-claude <資料夾> <claude 的參數…>`):依資料夾裡 `scenario`、`account`
//! 的內容回應，參數、環境與收到的每一行都記在資料夾裡。所以不用 libtest(`harness = false`)。

mod install_support;
mod support;

use std::future::Future;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use install_support::push_backend::{FakePushBackend, pair_home};
use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::claude_cli::ClaudeCli;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, UsageClis, recorded, start_service_with_claude_cli, start_service_with_observer_and_usage};
use tempfile::TempDir;

const FAKE_CLAUDE: &str = "fake-claude";
const EMAIL: &str = "ray@example.com";

// MARK: - 假的 claude

fn fake_claude(arguments: &[String]) -> i32 {
    let directory = PathBuf::from(&arguments[0]);
    let mut launches = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("launches")).unwrap();
    writeln!(launches, "launch").unwrap();
    std::fs::write(directory.join("arguments"), serde_json::to_string(&arguments[1..]).unwrap()).unwrap();
    let environment: Vec<String> = [
        "ENABLE_CLAUDEAI_MCP_SERVERS",
        "CLAUDE_CODE_AUTO_CONNECT_IDE",
        "CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL",
    ]
    .iter()
    .map(|name| format!("{name}={}", std::env::var(name).unwrap_or_default()))
    .collect();
    std::fs::write(directory.join("environment"), environment.join("\n")).unwrap();
    let scenario = std::fs::read_to_string(directory.join("scenario")).unwrap_or_default().trim().to_owned();
    if scenario == "exit" {
        return 3;
    }
    let account: Value = std::fs::read_to_string(directory.join("account"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"email": EMAIL, "organization": "Ray's Team", "subscriptionType": "max", "tokenSource": "claude.ai"}));
    let mut received = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("received")).unwrap();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    // 控制回應之外的輸出：主機服務略過。
    writeln!(out, "not json").unwrap();
    writeln!(out, "{}", json!({"type": "system", "subtype": "init", "session_id": "x"})).unwrap();
    out.flush().unwrap();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        writeln!(received, "{line}").unwrap();
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["type"] != "control_request" {
            continue;
        }
        let request_id = message["request_id"].clone();
        let response = match message["request"]["subtype"].as_str() {
            Some("initialize") => json!({"subtype": "success", "request_id": request_id, "response": {"commands": [], "account": account}}),
            Some("get_usage") => {
                if scenario == "slow" {
                    std::thread::sleep(Duration::from_millis(1500));
                }
                usage_response(&scenario, request_id)
            }
            _ => continue,
        };
        // 回應前先送一則 request_id 不同的控制回應：主機服務只收自己的。
        writeln!(
            out,
            "{}",
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "other", "response": {}}})
        )
        .unwrap();
        writeln!(out, "{}", json!({"type": "control_response", "response": response})).unwrap();
        out.flush().unwrap();
    }
    0
}

fn usage_response(scenario: &str, request_id: Value) -> Value {
    let success = |rate_limits: Value| {
        json!({"subtype": "success", "request_id": request_id, "response": {
            "session": {"total_cost_usd": 0},
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": rate_limits,
            "future_field": {"anything": [1, 2]}
        }})
    };
    match scenario {
        "usage" | "slow" | "" => success(json!({
            "five_hour": {"utilization": 42.5, "resets_at": "2030-01-02T03:04:05.678901+00:00"},
            "seven_day": {"utilization": 12, "resets_at": "2030-01-08T00:00:00+08:00", "extra": true},
            "model_scoped": [{"display_name": "Opus", "utilization": 3, "resets_at": null}],
            "extra_usage": {"is_enabled": false},
            "spend": {"enabled": false}
        })),
        "high" => success(json!({
            "five_hour": {"utilization": 85.0, "resets_at": "2030-01-02T03:04:05Z"},
            "seven_day": {"utilization": 96.0, "resets_at": "2030-01-08T00:00:00Z"}
        })),
        "odd" => success(json!({
            "five_hour": {"utilization": null, "resets_at": "2030-01-02T03:04:05Z"},
            "seven_day": {"utilization": 150.0, "resets_at": "not a time"},
            "unknown_window": {"utilization": 99}
        })),
        "past-reset" => success(json!({
            "five_hour": {"utilization": 80, "resets_at": "2020-01-01T00:00:00Z"},
            "seven_day": {"utilization": 30, "resets_at": "2030-01-08T00:00:00Z"}
        })),
        "unavailable" => json!({"subtype": "success", "request_id": request_id, "response": {
            "session": {}, "subscription_type": null, "rate_limits_available": false, "rate_limits": null
        }}),
        "error" => json!({"subtype": "error", "request_id": request_id, "error": "usage endpoint failed"}),
        other => panic!("unknown scenario {other}"),
    }
}

// MARK: - 測試環境

struct Harness {
    _herdr: FakeHerdr,
    fake: TempDir,
    home: TempDir,
    service: TestHostService,
}

impl Harness {
    async fn start(scenario: &str) -> Harness {
        let fake = tempfile::tempdir().unwrap();
        std::fs::write(fake.path().join("scenario"), scenario).unwrap();
        let claude = ClaudeCli::at_path(
            std::env::current_exe().unwrap(),
            vec![FAKE_CLAUDE.to_owned(), fake.path().to_string_lossy().into_owned()],
        );
        Harness::with_claude(claude, fake).await
    }

    async fn with_claude(claude: ClaudeCli, fake: TempDir) -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let home = tempfile::tempdir().unwrap();
        let service = start_service_with_claude_cli(herdr.socket.clone(), home.path().to_owned(), claude).await;
        Harness {
            _herdr: herdr,
            fake,
            home,
            service,
        }
    }

    /// 觀察者開著、沒有任何 app 連線;假 herdr 有 pane w1:pA、w1:pB(可推 Agent 狀態事件)。
    async fn observing(scenario: &str) -> Harness {
        let fake = tempfile::tempdir().unwrap();
        std::fs::write(fake.path().join("scenario"), scenario).unwrap();
        let claude = ClaudeCli::at_path(
            std::env::current_exe().unwrap(),
            vec![FAKE_CLAUDE.to_owned(), fake.path().to_string_lossy().into_owned()],
        );
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
            ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ])
        .await;
        let home = tempfile::tempdir().unwrap();
        let options = ObserverOptions {
            reconnect_initial: Duration::from_millis(20),
            reconnect_maximum: Duration::from_millis(80),
            ..ObserverOptions::default()
        };
        let usage_clis = UsageClis { claude, ..UsageClis::none() };
        let service = start_service_with_observer_and_usage(herdr.socket.clone(), home.path().to_owned(), options, usage_clis).await;
        herdr
            .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().any(|method| method == "session.snapshot"))
            .await;
        service.observer_subscribed().await;
        Harness {
            _herdr: herdr,
            fake,
            home,
            service,
        }
    }

    /// herdr 回報 pane 上的 Agent 狀態變了。
    fn agent_status(&self, agent: &str, pane_id: &str, status: &str) {
        self._herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": agent, "agent_status": status, "pane_id": pane_id, "workspace_id": "w1"}}),
        );
    }

    /// Agent 做完一輪:working 之後變 idle。
    fn finish_round(&self, agent: &str, pane_id: &str) {
        self.agent_status(agent, pane_id, "working");
        self.agent_status(agent, pane_id, "idle");
    }

    async fn client(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
            .await;
        client
    }

    async fn request(&self) -> Value {
        self.client().await.request(json!({"type": "usage.claude", "request_id": "u1"})).await
    }

    async fn refresh(&self) -> Value {
        self.client()
            .await
            .request(json!({"type": "usage.claude", "request_id": "u2", "refresh": true}))
            .await
    }

    fn set(&self, name: &str, contents: &str) {
        std::fs::write(self.fake.path().join(name), contents).unwrap();
    }

    fn launches(&self) -> usize {
        std::fs::read_to_string(self.fake.path().join("launches")).unwrap_or_default().lines().count()
    }

    fn received(&self) -> Vec<Value> {
        std::fs::read_to_string(self.fake.path().join("received"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.fake.path().join(name)).unwrap_or_default()
    }
}

fn is_rfc3339_seconds(text: &str) -> bool {
    text.len() == 20 && text.ends_with('Z') && text.as_bytes()[10] == b'T'
}

fn expected_periods() -> Value {
    json!([
        {"kind": "five_hour", "used_percentage": 42.5, "resets_at": "2030-01-02T03:04:05Z"},
        {"kind": "week", "used_percentage": 12.0, "resets_at": "2030-01-07T16:00:00Z"}
    ])
}

// MARK: - 測試

async fn reads_plan_usage_and_account_through_get_usage() {
    let harness = Harness::start("usage").await;

    let reply = harness.request().await;

    assert_eq!(reply["type"], "usage.claude.result", "{reply}");
    assert_eq!(reply["request_id"], "u1");
    assert_eq!(reply["installed"], true);
    assert!(is_rfc3339_seconds(reply["captured_at"].as_str().unwrap()), "{reply}");
    assert_eq!(reply["periods"], expected_periods(), "{reply}");
    assert_eq!(reply["account_email"], EMAIL);
    assert_eq!(reply["account_workspace"], "Ray's Team");
    assert!(reply.get("stale").is_none(), "{reply}");
}

async fn the_query_runs_no_hooks_opens_no_conversation_and_sends_no_message() {
    let harness = Harness::start("usage").await;

    harness.request().await;

    let arguments: Vec<String> = serde_json::from_str(&harness.file("arguments")).unwrap();
    for expected in [
        "--input-format",
        "--output-format",
        "--setting-sources=",
        r#"--settings={"disableAllHooks":true}"#,
        "--strict-mcp-config",
        "--no-session-persistence",
    ] {
        assert!(arguments.iter().any(|argument| argument == expected), "少了 {expected}:{arguments:?}");
    }
    assert!(!arguments.iter().any(|argument| argument == "-p" || argument == "--print"), "{arguments:?}");
    let environment = harness.file("environment");
    assert!(environment.contains("ENABLE_CLAUDEAI_MCP_SERVERS=false"), "{environment}");
    let received = harness.received();
    assert!(received.iter().all(|message| message["type"] == "control_request"), "只送控制請求:{received:?}");
    let subtypes: Vec<&str> = received.iter().map(|message| message["request"]["subtype"].as_str().unwrap()).collect();
    assert_eq!(subtypes, ["initialize", "get_usage"]);
}

async fn unknown_fields_and_odd_values_do_not_break_parsing() {
    let harness = Harness::start("odd").await;

    let reply = harness.request().await;

    // 5 小時沒有比例：略過;7 天比例夾到 100,重置時間看不懂就省略;不認得的視窗忽略。
    assert_eq!(reply["periods"], json!([{"kind": "week", "used_percentage": 100.0}]), "{reply}");
}

async fn windows_whose_reset_time_has_passed_are_omitted() {
    let harness = Harness::start("past-reset").await;

    let reply = harness.request().await;

    assert_eq!(
        reply["periods"],
        json!([{"kind": "week", "used_percentage": 30.0, "resets_at": "2030-01-08T00:00:00Z"}]),
        "{reply}"
    );
}

async fn a_second_query_within_five_minutes_reuses_the_last_answer() {
    let harness = Harness::start("usage").await;

    let first = harness.request().await;
    let second = harness.request().await;

    assert_eq!(harness.launches(), 1);
    assert_eq!(second["periods"], expected_periods(), "{second}");
    assert_eq!(second["captured_at"], first["captured_at"]);
}

async fn a_manual_refresh_always_queries() {
    let harness = Harness::start("usage").await;

    harness.request().await;
    let refreshed = harness.refresh().await;

    assert_eq!(harness.launches(), 2);
    assert_eq!(refreshed["type"], "usage.claude.result", "{refreshed}");
    assert_eq!(refreshed["request_id"], "u2");
}

async fn concurrent_queries_run_claude_only_once() {
    let harness = Harness::start("slow").await;
    let mut first = harness.client().await;
    let mut second = harness.client().await;

    let (first_reply, second_reply) = tokio::join!(
        first.request(json!({"type": "usage.claude", "request_id": "a"})),
        second.request(json!({"type": "usage.claude", "request_id": "b"}))
    );

    assert_eq!(harness.launches(), 1);
    assert_eq!(first_reply["periods"], expected_periods(), "{first_reply}");
    assert_eq!(second_reply["periods"], expected_periods(), "{second_reply}");
}

async fn a_failed_query_returns_the_last_value_and_its_time_without_retrying() {
    let harness = Harness::start("usage").await;
    let first = harness.request().await;
    harness.set("scenario", "error");

    let failed = harness.refresh().await;
    let afterwards = harness.request().await;

    assert_eq!(failed["type"], "usage.claude.result", "{failed}");
    assert_eq!(failed["stale"], true, "{failed}");
    assert_eq!(failed["periods"], expected_periods());
    assert_eq!(failed["captured_at"], first["captured_at"]);
    assert_eq!(failed["account_email"], EMAIL);
    assert_eq!(afterwards["stale"], true, "{afterwards}");
    assert_eq!(harness.launches(), 2, "失敗後 5 分鐘內不再自動重試");
}

async fn failures_without_a_previous_value_have_their_own_error_codes() {
    let unavailable = Harness::start("unavailable").await.request().await;
    let failed = Harness::start("error").await.request().await;
    let exits = Harness::start("exit").await.request().await;
    let missing = Harness::with_claude(
        ClaudeCli::at_path(PathBuf::from("/nonexistent/claude"), Vec::new()),
        tempfile::tempdir().unwrap(),
    )
    .await
    .request()
    .await;

    assert_eq!(unavailable["code"], "claude_not_signed_in", "{unavailable}");
    assert_eq!(failed["code"], "claude_usage_failed", "{failed}");
    assert_eq!(failed["message"], "usage endpoint failed");
    assert_eq!(exits["code"], "claude_usage_failed", "{exits}");
    assert_eq!(missing["code"], "claude_cli_not_found", "{missing}");
}

async fn after_switching_accounts_the_old_value_is_never_shown() {
    let harness = Harness::start("usage").await;
    harness.request().await;
    harness.set("account", &json!({"email": "someone-else@example.com", "tokenSource": "claude.ai"}).to_string());
    harness.set("scenario", "error");

    let reply = harness.refresh().await;

    assert_eq!(reply["code"], "claude_usage_failed", "{reply}");
}

async fn signing_out_drops_the_last_value() {
    let harness = Harness::start("usage").await;
    harness.request().await;
    harness.set("scenario", "unavailable");

    let reply = harness.refresh().await;

    assert_eq!(reply["code"], "claude_not_signed_in", "{reply}");
}

async fn the_account_email_is_never_written_to_host_records() {
    let harness = Harness::start("usage").await;

    harness.request().await;

    let records = harness.service.stored_files();
    assert!(!records.contains(EMAIL), "email 不能寫進主機服務的檔案:{records}");
}

async fn read_only_devices_can_read_usage() {
    let harness = Harness::start("usage").await;
    let device = harness.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&harness.service, Some(&device.device_token)).await;
    client
        .request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"}))
        .await;

    let reply = client.request(json!({"type": "usage.claude", "request_id": "u1"})).await;

    assert_eq!(reply["type"], "usage.claude.result", "{reply}");
}

// MARK: - 用量通知順帶發出(#145)

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FIVE_HOUR_RESET: u64 = 1_893_553_445;
const WEEK_RESET: u64 = 1_894_060_800;

fn paired_backend(harness: &Harness) -> FakePushBackend {
    let backend = FakePushBackend::start();
    pair_home(harness.home.path(), "phone", &backend.endpoint(), KEY);
    backend
}

fn usage_body(threshold: u64, resets_at: u64) -> Value {
    json!({"key": KEY, "status": "usage", "agent": "claude", "threshold": threshold, "resetsAt": resets_at})
}

async fn a_finished_query_round_sends_the_notifications_it_crossed() {
    let harness = Harness::start("high").await;
    let backend = paired_backend(&harness);

    harness.request().await;

    let mut sent = backend.wait_for_bodies(3);
    sent.sort_by_key(|body| (body["resetsAt"].as_u64(), body["threshold"].as_u64()));
    assert_eq!(
        sent,
        vec![usage_body(80, FIVE_HOUR_RESET), usage_body(80, WEEK_RESET), usage_body(95, WEEK_RESET)],
        "{sent:?}"
    );
}

async fn answers_served_from_the_five_minute_limit_and_refreshes_do_not_resend() {
    let harness = Harness::start("high").await;
    let backend = paired_backend(&harness);
    harness.request().await;
    backend.wait_for_bodies(3);

    harness.request().await;
    harness.refresh().await;

    support::blocking_work_settled().await;
    assert_eq!(backend.bodies_settled().len(), 3);
}

async fn a_failed_query_sends_nothing() {
    let harness = Harness::start("error").await;
    let backend = paired_backend(&harness);

    harness.request().await;

    support::blocking_work_settled().await;
    assert!(backend.bodies_settled().is_empty());
}

async fn a_backend_that_rejects_antigravity_does_not_stop_claude_notifications() {
    let harness = Harness::start("high").await;
    let backend = paired_backend(&harness);
    backend.reject_agent("agy");
    let directory = harness.home.path().join(".purrdr/antigravity-usage");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("usage.json"),
        json!({"captured_at": 1_000_000, "status_line_input": {"quota": {"gemini-5h": {"remaining_fraction": 0.05, "reset_time": "2099-07-06T07:50:32Z"}}}})
            .to_string(),
    )
    .unwrap();

    harness.client().await.request(json!({"type": "usage.antigravity", "request_id": "a1"})).await;
    harness.request().await;

    let sent = backend.wait_for_bodies(3);
    assert!(sent.iter().all(|body| body["agent"] == "claude"), "{sent:?}");
    support::blocking_work_settled().await;
    assert_eq!(backend.bodies_settled().len(), 3);
}

// MARK: - Agent 做完一輪就查用量(#145,ADR-0023)

async fn a_finished_claude_round_queries_usage_and_notifies_without_any_app() {
    let harness = Harness::observing("high").await;
    let backend = paired_backend(&harness);

    harness.finish_round("claude", "w1:pA");

    let mut sent = backend.wait_for_bodies(3);
    sent.sort_by_key(|body| (body["resetsAt"].as_u64(), body["threshold"].as_u64()));
    assert_eq!(
        sent,
        vec![usage_body(80, FIVE_HOUR_RESET), usage_body(80, WEEK_RESET), usage_body(95, WEEK_RESET)],
        "{sent:?}"
    );
    assert_eq!(harness.launches(), 1);
}

async fn two_rounds_within_five_minutes_query_only_once() {
    let harness = Harness::observing("high").await;
    let backend = paired_backend(&harness);
    harness.finish_round("claude", "w1:pA");
    backend.wait_for_bodies(3);

    harness.finish_round("claude", "w1:pB");
    harness.finish_round("claude", "w1:pA");

    // 1 筆訂閱加 2 加 4 筆狀態事件都處理完、派出去的查詢都做完(不靠 sleep,#354)。
    harness.service.work_signal().settled("event", 1 + 2 + 4).await;
    assert_eq!(backend.bodies().len(), 3);
    assert_eq!(harness.launches(), 1);
}

async fn a_round_of_another_agent_does_not_query_claude() {
    let harness = Harness::observing("high").await;
    let backend = paired_backend(&harness);

    harness.finish_round("pi", "w1:pA");

    harness.service.work_signal().settled("event", 1 + 2).await;
    assert!(backend.bodies().is_empty());
    assert_eq!(harness.launches(), 0);
}

async fn without_a_pairing_a_finished_round_does_not_start_claude() {
    let harness = Harness::observing("high").await;

    harness.finish_round("claude", "w1:pA");

    harness.service.work_signal().settled("event", 1 + 2).await;
    assert_eq!(harness.launches(), 0);
}

// MARK: - 執行

const EVENT_DRIVEN: [&str; 4] = [
    "a_finished_claude_round_queries_usage_and_notifies_without_any_app",
    "two_rounds_within_five_minutes_query_only_once",
    "a_round_of_another_agent_does_not_query_claude",
    "without_a_pairing_a_finished_round_does_not_start_claude",
];

type TestCase = (&'static str, fn() -> Pin<Box<dyn Future<Output = ()>>>);

fn tests() -> Vec<TestCase> {
    vec![
        ("reads_plan_usage_and_account_through_get_usage", || {
            Box::pin(reads_plan_usage_and_account_through_get_usage())
        }),
        ("the_query_runs_no_hooks_opens_no_conversation_and_sends_no_message", || {
            Box::pin(the_query_runs_no_hooks_opens_no_conversation_and_sends_no_message())
        }),
        ("unknown_fields_and_odd_values_do_not_break_parsing", || {
            Box::pin(unknown_fields_and_odd_values_do_not_break_parsing())
        }),
        ("windows_whose_reset_time_has_passed_are_omitted", || {
            Box::pin(windows_whose_reset_time_has_passed_are_omitted())
        }),
        ("a_second_query_within_five_minutes_reuses_the_last_answer", || {
            Box::pin(a_second_query_within_five_minutes_reuses_the_last_answer())
        }),
        ("a_manual_refresh_always_queries", || Box::pin(a_manual_refresh_always_queries())),
        (
            "concurrent_queries_run_claude_only_once",
            || Box::pin(concurrent_queries_run_claude_only_once()),
        ),
        ("a_failed_query_returns_the_last_value_and_its_time_without_retrying", || {
            Box::pin(a_failed_query_returns_the_last_value_and_its_time_without_retrying())
        }),
        ("failures_without_a_previous_value_have_their_own_error_codes", || {
            Box::pin(failures_without_a_previous_value_have_their_own_error_codes())
        }),
        ("after_switching_accounts_the_old_value_is_never_shown", || {
            Box::pin(after_switching_accounts_the_old_value_is_never_shown())
        }),
        ("signing_out_drops_the_last_value", || Box::pin(signing_out_drops_the_last_value())),
        ("the_account_email_is_never_written_to_host_records", || {
            Box::pin(the_account_email_is_never_written_to_host_records())
        }),
        ("read_only_devices_can_read_usage", || Box::pin(read_only_devices_can_read_usage())),
        ("a_finished_claude_round_queries_usage_and_notifies_without_any_app", || {
            Box::pin(a_finished_claude_round_queries_usage_and_notifies_without_any_app())
        }),
        ("two_rounds_within_five_minutes_query_only_once", || {
            Box::pin(two_rounds_within_five_minutes_query_only_once())
        }),
        ("a_round_of_another_agent_does_not_query_claude", || {
            Box::pin(a_round_of_another_agent_does_not_query_claude())
        }),
        ("without_a_pairing_a_finished_round_does_not_start_claude", || {
            Box::pin(without_a_pairing_a_finished_round_does_not_start_claude())
        }),
        ("a_finished_query_round_sends_the_notifications_it_crossed", || {
            Box::pin(a_finished_query_round_sends_the_notifications_it_crossed())
        }),
        ("answers_served_from_the_five_minute_limit_and_refreshes_do_not_resend", || {
            Box::pin(answers_served_from_the_five_minute_limit_and_refreshes_do_not_resend())
        }),
        ("a_failed_query_sends_nothing", || Box::pin(a_failed_query_sends_nothing())),
        ("a_backend_that_rejects_antigravity_does_not_stop_claude_notifications", || {
            Box::pin(a_backend_that_rejects_antigravity_does_not_stop_claude_notifications())
        }),
    ]
}

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some(FAKE_CLAUDE) {
        return std::process::ExitCode::from(fake_claude(&arguments[1..]) as u8);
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
            // 請求驅動的測試在「只有 1 條 blocking 執行緒」的 runtime 跑,`support::blocking_work_settled` 才能當屏障;
            // herdr 事件驅動的(做完一輪才查用量)靠主機服務的完成訊號(`work_signal`),要在一般 runtime 跑(#354)。
            let mut builder = tokio::runtime::Builder::new_multi_thread();
            if !EVENT_DRIVEN.contains(name) {
                builder.max_blocking_threads(1);
            }
            builder.enable_all().build().unwrap().block_on(test());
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

//! Codex 的方案用量(raychiutw/purrdr.host#62):`usage.codex` 由主機服務執行一次 `codex app-server`,
//! 讀 `account/rateLimits/read`(與 app 經 SSH 的 `CodexPlanUsageHost` 同一套交談)。
//!
//! 假的 codex 就是這支測試執行檔本身(`fake-codex <資料夾> app-server`):依資料夾裡 `scenario` 的內容回應，
//! 收到的每一行記在 `received`。所以不用 libtest(`harness = false`)。

mod install_support;
mod support;

use std::future::Future;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::pin::Pin;

use install_support::push_backend::{FakePushBackend, pair_home};
use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::codex_usage::CodexCli;
use serde_json::{Value, json};
use support::fake_orca::FakeOrca;
use support::orca_usage::{App, CHAT, TERMINAL, account_usage, orca_with_a_chat, orca_with_a_terminal, reported_periods};
use support::{
    FakeHerdr, TestClient, TestHostService, UsageClis, recorded, start_service_paired_with_orca_and_usage, start_service_with_codex_cli,
    start_service_with_codex_cli_and_home, start_service_with_observer_and_usage,
};
use tempfile::TempDir;

const FAKE_CODEX: &str = "fake-codex";
const EMAIL: &str = "ray@example.com";

// MARK: - 假的 codex

/// `fake-codex <資料夾> app-server`:一行一則 JSON-RPC(不帶 jsonrpc 欄位,同 codex app-server 的 stdio)。
fn fake_codex(arguments: &[String]) -> i32 {
    let directory = PathBuf::from(&arguments[0]);
    assert_eq!(arguments[1..], ["app-server".to_owned()], "只執行 app-server");
    let scenario = std::fs::read_to_string(directory.join("scenario")).unwrap_or_default();
    if scenario.trim() == "exit" {
        return 3;
    }
    std::fs::write(directory.join("path"), std::env::var("PATH").unwrap_or_default()).unwrap();
    let mut launches = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("launches")).unwrap();
    writeln!(launches, "launch").unwrap();
    let account: Value = std::fs::read_to_string(directory.join("account"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"type": "chatgpt", "email": EMAIL, "planType": "plus", "workspaceName": "Ray's Workspace"}));
    let mut received = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("received")).unwrap();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        writeln!(received, "{line}").unwrap();
        let message: Value = serde_json::from_str(&line).unwrap();
        let reply = match (message["method"].as_str(), message["id"].as_i64()) {
            (Some("initialize"), Some(id)) => json!({"id": id, "result": {"userAgent": "codex/0.1"}}),
            // codex 0.180 起,沒帶 params 的 account/read 被當成格式錯誤。
            (Some("account/read"), Some(id)) if !message["params"].is_object() => {
                json!({"id": id, "error": {"code": -32600, "message": "Invalid request: missing field `params`"}})
            }
            (Some("account/read"), Some(id)) => json!({"id": id, "result": {"account": account, "requiresOpenaiAuth": true,
                "workspaceRouting": {"chatgptAccountId": "acct-1"}, "futureField": 1}}),
            (Some("account/rateLimits/read"), Some(id)) => {
                // 回應前先送一則通知，與一則 id 相同的 app-server 請求：主機服務只收回應。
                writeln!(out, "{}", json!({"method": "account/updated", "params": {}})).unwrap();
                writeln!(out, "{}", json!({"method": "item/tool/requestUserInput", "id": id, "params": {}})).unwrap();
                rate_limits_reply(scenario.trim(), id)
            }
            _ => continue,
        };
        writeln!(out, "{reply}").unwrap();
        out.flush().unwrap();
    }
    0
}

fn rate_limits_reply(scenario: &str, id: i64) -> Value {
    match scenario {
        "buckets" => json!({"id": id, "result": {
            "rateLimits": {"primary": {"usedPercent": 99.0}},
            "rateLimitsByLimitId": {
                "other": {"primary": {"usedPercent": 88.0}},
                "codex": {
                    "primary": {"usedPercent": 42.4, "windowDurationMins": 300, "resetsAt": 1_895_000_000},
                    "secondary": {"usedPercent": 12.6, "windowDurationMins": 10080}
                }
            }
        }}),
        "high" => json!({"id": id, "result": {"rateLimits": {
            "primary": {"usedPercent": 96.0, "windowDurationMins": 300, "resetsAt": 1_895_000_000},
            "secondary": {"usedPercent": 50.0, "windowDurationMins": 10080}
        }}}),
        "single" => json!({"id": id, "result": {"rateLimits": {
            "primary": {"usedPercent": 150.0},
            "secondary": {"usedPercent": -3.0, "windowDurationMins": 10080, "resetsAt": 1_895_000_000}
        }}}),
        "remap" => json!({"id": id, "result": {"rateLimits": {
            "primary": {"usedPercent": 70.0, "windowDurationMins": 10080, "resetsAt": 1_895_000_000.6},
            "secondary": {"usedPercent": 5.0, "windowDurationMins": 10080}
        }}}),
        "monthly" => json!({"id": id, "result": {"rateLimits": {
            "primary": {"usedPercent": 70.0, "windowDurationMins": 43200},
            "secondary": {"usedPercent": 5.0, "windowDurationMins": 10080}
        }}}),
        "not-signed-in" => json!({"id": id, "error": {"code": -32600, "message": "authentication required to read rate limits"}}),
        "fails" => json!({"id": id, "error": {"code": -32603, "message": "upstream timeout"}}),
        "unreadable" => json!({"id": id, "result": {"something": "else"}}),
        other => panic!("unknown scenario {other}"),
    }
}

// MARK: - 測試環境

struct Harness {
    _herdr: FakeHerdr,
    fake: TempDir,
    service: TestHostService,
}

impl Harness {
    async fn start(scenario: &str) -> Harness {
        let fake = tempfile::tempdir().unwrap();
        std::fs::write(fake.path().join("scenario"), scenario).unwrap();
        let codex = CodexCli::at_path(
            std::env::current_exe().unwrap(),
            vec![FAKE_CODEX.to_owned(), fake.path().to_string_lossy().into_owned()],
        );
        Harness::with_codex(codex, fake).await
    }

    async fn with_codex(codex: CodexCli, fake: TempDir) -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let service = start_service_with_codex_cli(herdr.socket.clone(), codex).await;
        Harness { _herdr: herdr, fake, service }
    }

    async fn request(&self) -> Value {
        self.send(json!({"type": "usage.codex", "request_id": "u1"})).await
    }

    async fn refresh(&self) -> Value {
        self.send(json!({"type": "usage.codex", "request_id": "u2", "refresh": true})).await
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        client.request(message).await
    }

    fn set(&self, name: &str, contents: &str) {
        std::fs::write(self.fake.path().join(name), contents).unwrap();
    }

    fn launches(&self) -> usize {
        std::fs::read_to_string(self.fake.path().join("launches")).unwrap_or_default().lines().count()
    }

    /// 假 codex 收到的 JSON-RPC 方法(依序)。
    fn received_methods(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.path().join("received"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["method"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn is_rfc3339_seconds(text: &str) -> bool {
    text.len() == 20 && text.ends_with('Z') && text.as_bytes()[10] == b'T'
}

// MARK: - 用量通知順帶發出(#145)

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

async fn a_finished_query_round_sends_the_notifications_it_crossed() {
    let fake = tempfile::tempdir().unwrap();
    std::fs::write(fake.path().join("scenario"), "high").unwrap();
    let codex = CodexCli::at_path(
        std::env::current_exe().unwrap(),
        vec![FAKE_CODEX.to_owned(), fake.path().to_string_lossy().into_owned()],
    );
    let home = tempfile::tempdir().unwrap();
    let backend = FakePushBackend::start();
    pair_home(home.path(), "phone", &backend.endpoint(), KEY);
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service_with_codex_cli_and_home(herdr.socket.clone(), home.path().to_owned(), codex).await;
    let mut client = TestClient::connect(&service).await;
    client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;

    client.request(json!({"type": "usage.codex", "request_id": "u1"})).await;
    client.request(json!({"type": "usage.codex", "request_id": "u2"})).await;

    let mut sent = backend.wait_for_bodies(2);
    sent.sort_by_key(|body| body["threshold"].as_u64());
    let body = |threshold: u64| json!({"key": KEY, "status": "usage", "agent": "codex", "threshold": threshold, "resetsAt": 1_895_000_000_u64});
    assert_eq!(sent, vec![body(80), body(95)], "{sent:?}");
    service.background_sends_settled().await;
    assert_eq!(backend.bodies().len(), 2, "第二次查詢走快取，也不重送");
}

async fn a_finished_codex_round_queries_usage_and_notifies_without_any_app() {
    let fake = tempfile::tempdir().unwrap();
    std::fs::write(fake.path().join("scenario"), "high").unwrap();
    let codex = CodexCli::at_path(
        std::env::current_exe().unwrap(),
        vec![FAKE_CODEX.to_owned(), fake.path().to_string_lossy().into_owned()],
    );
    let home = tempfile::tempdir().unwrap();
    let backend = FakePushBackend::start();
    pair_home(home.path(), "phone", &backend.endpoint(), KEY);
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await;
    let options = ObserverOptions {
        reconnect_initial: std::time::Duration::from_millis(20),
        reconnect_maximum: std::time::Duration::from_millis(80),
        ..ObserverOptions::default()
    };
    let usage_clis = UsageClis { codex, ..UsageClis::none() };
    let service = start_service_with_observer_and_usage(herdr.socket.clone(), home.path().to_owned(), options, usage_clis).await;
    herdr
        .wait_until(|herdr| herdr.open_subscriptions() == 1 && herdr.methods().iter().any(|method| method == "session.snapshot"))
        .await;
    service.observer_subscribed().await;

    for status in ["working", "idle"] {
        herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": "codex", "agent_status": status, "pane_id": "w1:pA", "workspace_id": "w1"}}),
        );
    }

    let mut sent = backend.wait_for_bodies(2);
    sent.sort_by_key(|body| body["threshold"].as_u64());
    assert_eq!(
        sent.iter().map(|body| body["agent"].clone()).collect::<Vec<_>>(),
        [json!("codex"), json!("codex")],
        "{sent:?}"
    );

    // 5 分鐘內再做完幾輪:共用 app 的限制，不再起 codex。
    for _ in 0..2 {
        for status in ["working", "idle"] {
            herdr.push_event(
                json!({"event": "pane.agent_status_changed", "data": {"agent": "codex", "agent_status": status, "pane_id": "w1:pB", "workspace_id": "w1"}}),
            );
        }
    }
    // FakeHerdr 送出的事件(訂閱成功加每個狀態事件)都處理完、派出去的用量查詢與通知都做完,之後沒有再起 codex 才算數(不手寫事件數,#354)。
    service.observer_caught_up(&herdr).await;
    let launches = std::fs::read_to_string(fake.path().join("launches")).unwrap_or_default().lines().count();
    assert_eq!(launches, 1);
}

// MARK: - 測試

async fn reads_the_codex_bucket() {
    let harness = Harness::start("buckets").await;

    let reply = harness.request().await;

    assert_eq!(reply["type"], "usage.codex.result", "{reply}");
    assert_eq!(reply["request_id"], "u1");
    assert!(is_rfc3339_seconds(reply["captured_at"].as_str().unwrap()), "{reply}");
    assert_eq!(
        reply["periods"],
        json!([
            {"kind": "five_hour", "used_percentage": 42.4, "resets_at": "2030-01-18T20:53:20Z"},
            {"kind": "week", "used_percentage": 12.6}
        ])
    );
    assert_eq!(reply["account_email"], EMAIL);
    assert_eq!(reply["account_workspace"], "Ray's Workspace");
    assert_eq!(
        harness.received_methods(),
        ["initialize", "initialized", "account/read", "account/rateLimits/read"]
    );
}

async fn a_second_query_within_five_minutes_reuses_the_answer_unless_refreshed() {
    let harness = Harness::start("buckets").await;

    let first = harness.request().await;
    let second = harness.request().await;
    let refreshed = harness.refresh().await;

    assert_eq!(second["captured_at"], first["captured_at"], "{second}");
    assert_eq!(second["periods"], first["periods"]);
    assert_eq!(refreshed["type"], "usage.codex.result", "{refreshed}");
    assert_eq!(harness.launches(), 2);
}

async fn a_failed_query_returns_the_last_value_of_the_same_account() {
    let harness = Harness::start("buckets").await;
    let first = harness.request().await;
    harness.set("scenario", "fails");

    let failed = harness.refresh().await;
    harness.set(
        "account",
        &json!({"type": "chatgpt", "email": "someone-else@example.com", "planType": "plus"}).to_string(),
    );
    let other_account = harness.refresh().await;

    assert_eq!(failed["stale"], true, "{failed}");
    assert_eq!(failed["captured_at"], first["captured_at"]);
    assert_eq!(failed["periods"], first["periods"]);
    assert_eq!(other_account["code"], "codex_failed", "換帳號後不顯示舊帳號的值:{other_account}");
}

async fn without_buckets_reads_rate_limits_and_clamps_percentages() {
    let harness = Harness::start("single").await;

    let reply = harness.request().await;

    assert_eq!(
        reply["periods"],
        json!([
            {"kind": "five_hour", "used_percentage": 100.0},
            {"kind": "week", "used_percentage": 0.0, "resets_at": "2030-01-18T20:53:20Z"}
        ]),
        "{reply}"
    );
}

async fn window_length_decides_the_kind_and_duplicates_are_skipped() {
    let harness = Harness::start("remap").await;

    let reply = harness.request().await;

    // primary 是一週長：算 week;secondary 也是 week,重複的略過。重置時間帶小數也收。
    assert_eq!(
        reply["periods"],
        json!([{"kind": "week", "used_percentage": 70.0, "resets_at": "2030-01-18T20:53:20Z"}]),
        "{reply}"
    );
}

/// 背景服務的 PATH 只有系統目錄;npm 裝的 codex 是 `#!/usr/bin/env node`,要在 codex 所在的資料夾找得到 node。
async fn codex_runs_with_its_own_folder_first_on_path() {
    let harness = Harness::start("buckets").await;

    harness.request().await;

    let path = std::fs::read_to_string(harness.fake.path().join("path")).unwrap();
    let first = std::env::split_paths(&path).next().unwrap();
    assert_eq!(first, std::env::current_exe().unwrap().parent().unwrap(), "{path}");
}

async fn failures_have_their_own_error_codes() {
    let not_signed_in = Harness::start("not-signed-in").await.request().await;
    let fails = Harness::start("fails").await.request().await;
    let unreadable = Harness::start("unreadable").await.request().await;
    let exits = Harness::start("exit").await.request().await;
    let missing = Harness::with_codex(CodexCli::at_path(PathBuf::from("/nonexistent/codex"), Vec::new()), tempfile::tempdir().unwrap())
        .await
        .request()
        .await;

    assert_eq!(not_signed_in["code"], "codex_not_signed_in", "{not_signed_in}");
    assert_eq!(fails["code"], "codex_failed", "{fails}");
    assert_eq!(fails["message"], "upstream timeout");
    assert_eq!(unreadable["code"], "codex_failed", "{unreadable}");
    assert_eq!(exits["code"], "codex_failed", "{exits}");
    assert_eq!(missing["code"], "codex_not_found", "{missing}");
}

async fn read_only_devices_can_read_usage() {
    let harness = Harness::start("buckets").await;
    let device = harness.service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&harness.service, Some(&device.device_token)).await;
    client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;

    let reply = client.request(json!({"type": "usage.codex", "request_id": "u1"})).await;

    assert_eq!(reply["type"], "usage.codex.result", "{reply}");
}

// MARK: - 執行

type TestCase = (&'static str, fn() -> Pin<Box<dyn Future<Output = ()>>>);

// MARK: - Orca 對話的方案用量

async fn codex_service(orca: &FakeOrca, home: &std::path::Path) -> Harness {
    let fake = tempfile::tempdir().unwrap();
    std::fs::write(fake.path().join("scenario"), "high").unwrap();
    let codex = CodexCli::at_path(
        std::env::current_exe().unwrap(),
        vec![FAKE_CODEX.to_owned(), fake.path().to_string_lossy().into_owned()],
    );
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let usage_clis = UsageClis { codex, ..UsageClis::none() };
    let service = start_service_paired_with_orca_and_usage(herdr.socket.clone(), orca, home.to_owned(), usage_clis).await;
    Harness { _herdr: herdr, fake, service }
}

fn codex_accounts(managed: Value, system_email: Value) -> Value {
    json!({ "claude": { "activeAccountId": null, "accounts": [] }, "rateLimits": {},
        "codex": { "activeAccountId": null, "accounts": managed,
            "systemDefault": { "hasAuth": true, "authKind": "oauth", "email": system_email, "providerAccountId": "acct-1", "workspaceLabel": null } } })
}

async fn codex_chat_usage(system_email: &str) -> Value {
    codex_chat_usage_between(system_email, json!("acct-1"), "local").await
}

async fn codex_chat_usage_between(system_email: &str, orca_account: Value, host_id: &str) -> Value {
    let orca = orca_with_a_chat("codex").await;
    orca.change_row("chat-a", json!({ "hostId": host_id }));
    // Codex 的 `system` 帳號不帶 email,要另外問。
    orca.answers("agentSession.accountUsage", account_usage(json!({"kind": "system"})));
    let mut listed = codex_accounts(json!([]), json!(system_email));
    listed["codex"]["systemDefault"]["providerAccountId"] = orca_account;
    orca.answers("accounts.list", listed);
    let home = tempfile::tempdir().unwrap();
    let harness = codex_service(&orca, home.path()).await;
    App::connect(&harness.service, CHAT).await.usage("codex", CHAT).await
}

async fn a_codex_chat_on_the_host_login_uses_the_host_reading() {
    let reply = codex_chat_usage(EMAIL).await;
    assert_eq!(reply["periods"][0]["used_percentage"], 96.0, "{reply}");
    assert_eq!(reply["account_email"], EMAIL, "{reply}");
}

async fn a_codex_chat_on_another_login_uses_what_orca_reports() {
    let reply = codex_chat_usage("other@example.com").await;
    assert_eq!(reply["periods"], reported_periods(7.0, 8.0), "{reply}");
    assert_eq!(reply["account_email"], "other@example.com", "{reply}");
}

async fn a_codex_chat_on_another_account_of_the_same_email_uses_what_orca_reports() {
    for orca_account in [json!("acct-2"), Value::Null] {
        let reply = codex_chat_usage_between(EMAIL, orca_account.clone(), "local").await;
        assert_eq!(reply["periods"], reported_periods(7.0, 8.0), "{orca_account} {reply}");
    }
}

async fn a_codex_chat_on_another_computer_does_not_borrow_this_computers_login() {
    let reply = codex_chat_usage_between(EMAIL, json!("acct-1"), "ssh:box").await;
    assert_eq!(reply["periods"], reported_periods(7.0, 8.0), "{reply}");
    assert!(reply["account_email"].is_null(), "{reply}");
}

async fn orca_thirty_day_usage(weekly: bool) -> Value {
    let orca = orca_with_a_chat("codex").await;
    let mut reported = account_usage(json!({"kind": "managed", "email": "other@example.com"}));
    reported["rateLimits"]["session"]["windowMinutes"] = json!(43200);
    if !weekly {
        reported["rateLimits"]["weekly"] = Value::Null;
    }
    orca.answers("agentSession.accountUsage", reported);
    let home = tempfile::tempdir().unwrap();
    let harness = codex_service(&orca, home.path()).await;
    App::connect(&harness.service, CHAT).await.usage("codex", CHAT).await
}

async fn an_orca_thirty_day_window_is_the_month_period_beside_the_real_week() {
    let month = json!({ "kind": "month", "used_percentage": 7.0, "resets_at": "2030-01-02T03:04:05Z" });
    let both = orca_thirty_day_usage(true).await;
    assert_eq!(both["periods"], json!([{ "kind": "week", "used_percentage": 8.0 }, month]), "{both}");
    let alone = orca_thirty_day_usage(false).await;
    assert_eq!(alone["periods"], json!([month]), "{alone}");
}

async fn a_thirty_day_window_of_the_host_codex_is_the_month_period_listed_last() {
    let reply = Harness::start("monthly").await.request().await;
    assert_eq!(
        reply["periods"],
        json!([{"kind": "week", "used_percentage": 5.0}, {"kind": "month", "used_percentage": 70.0}]),
        "{reply}"
    );
}

async fn codex_terminal_usage(managed: Value, codex_home: &str) -> Value {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join(codex_home).join("sessions/2026/01/01");
    std::fs::create_dir_all(&folder).unwrap();
    let transcript = folder.join("rollout.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let orca = orca_with_a_terminal("codex", &transcript).await;
    orca.answers("accounts.list", codex_accounts(managed, json!(EMAIL)));
    let harness = codex_service(&orca, home.path()).await;
    App::connect(&harness.service, TERMINAL).await.usage("codex", TERMINAL).await
}

async fn a_codex_terminal_without_managed_accounts_uses_the_host_reading() {
    let reply = codex_terminal_usage(json!([]), ".codex").await;
    assert_eq!(reply["periods"][0]["used_percentage"], 96.0, "{reply}");
}

async fn a_codex_terminal_with_another_codex_home_reports_no_usage() {
    let reply = codex_terminal_usage(json!([]), "orca/codex-home").await;
    assert_eq!(reply["periods"], json!([]), "{reply}");
}

async fn a_codex_terminal_with_managed_accounts_reports_no_usage() {
    let reply = codex_terminal_usage(json!([{ "id": "a1", "email": "work@example.com" }]), ".codex").await;
    assert_eq!(reply["type"], "usage.codex.result", "{reply}");
    assert_eq!(reply["periods"], json!([]), "{reply}");
    assert!(reply["account_email"].is_null(), "{reply}");
}

fn tests() -> Vec<TestCase> {
    vec![
        ("a_finished_codex_round_queries_usage_and_notifies_without_any_app", || {
            Box::pin(a_finished_codex_round_queries_usage_and_notifies_without_any_app())
        }),
        ("a_finished_query_round_sends_the_notifications_it_crossed", || {
            Box::pin(a_finished_query_round_sends_the_notifications_it_crossed())
        }),
        ("reads_the_codex_bucket", || Box::pin(reads_the_codex_bucket())),
        ("window_length_decides_the_kind_and_duplicates_are_skipped", || {
            Box::pin(window_length_decides_the_kind_and_duplicates_are_skipped())
        }),
        ("codex_runs_with_its_own_folder_first_on_path", || {
            Box::pin(codex_runs_with_its_own_folder_first_on_path())
        }),
        ("without_buckets_reads_rate_limits_and_clamps_percentages", || {
            Box::pin(without_buckets_reads_rate_limits_and_clamps_percentages())
        }),
        ("failures_have_their_own_error_codes", || Box::pin(failures_have_their_own_error_codes())),
        ("read_only_devices_can_read_usage", || Box::pin(read_only_devices_can_read_usage())),
        ("a_second_query_within_five_minutes_reuses_the_answer_unless_refreshed", || {
            Box::pin(a_second_query_within_five_minutes_reuses_the_answer_unless_refreshed())
        }),
        ("a_failed_query_returns_the_last_value_of_the_same_account", || {
            Box::pin(a_failed_query_returns_the_last_value_of_the_same_account())
        }),
        ("a_codex_chat_on_the_host_login_uses_the_host_reading", || {
            Box::pin(a_codex_chat_on_the_host_login_uses_the_host_reading())
        }),
        ("a_codex_chat_on_another_login_uses_what_orca_reports", || {
            Box::pin(a_codex_chat_on_another_login_uses_what_orca_reports())
        }),
        ("a_codex_terminal_without_managed_accounts_uses_the_host_reading", || {
            Box::pin(a_codex_terminal_without_managed_accounts_uses_the_host_reading())
        }),
        ("a_codex_terminal_with_another_codex_home_reports_no_usage", || {
            Box::pin(a_codex_terminal_with_another_codex_home_reports_no_usage())
        }),
        ("a_codex_chat_on_another_account_of_the_same_email_uses_what_orca_reports", || {
            Box::pin(a_codex_chat_on_another_account_of_the_same_email_uses_what_orca_reports())
        }),
        ("a_codex_chat_on_another_computer_does_not_borrow_this_computers_login", || {
            Box::pin(a_codex_chat_on_another_computer_does_not_borrow_this_computers_login())
        }),
        ("an_orca_thirty_day_window_is_the_month_period_beside_the_real_week", || {
            Box::pin(an_orca_thirty_day_window_is_the_month_period_beside_the_real_week())
        }),
        ("a_thirty_day_window_of_the_host_codex_is_the_month_period_listed_last", || {
            Box::pin(a_thirty_day_window_of_the_host_codex_is_the_month_period_listed_last())
        }),
        ("a_codex_terminal_with_managed_accounts_reports_no_usage", || {
            Box::pin(a_codex_terminal_with_managed_accounts_reports_no_usage())
        }),
    ]
}

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some(FAKE_CODEX) {
        return std::process::ExitCode::from(fake_codex(&arguments[1..]) as u8);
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

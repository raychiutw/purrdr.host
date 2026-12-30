//! Agent 整合的狀態、安裝、還原(raychiutw/purrdr.host#169):`agent_integration.status`／`install`／`restore`。
//! 以真正的 WebSocket client 從協定這一端驗證，外部行為只看回應、家目錄的檔案與假 herdr CLI 收到的指令。
//!
//! 假的 herdr CLI 就是這支測試執行檔本身(`fake-herdr <資料夾> <家目錄> integration …` 參數)，所以不用 libtest(`harness = false`)。
//! 它重現真 herdr 0.9.5 的輸出:文字取自 `fixtures/herdr-0.9.5/integration-cli/`(在隔離的家目錄實測錄下，
//! 路徑以 `{HOME}` 代替);`state/<target>` 記整合現在的狀態，`fail-install`／`mode` 等檔案切換情境，每次呼叫的參數記在 `calls`。

mod support;

use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use purrdr_host_service::herdr_cli::HerdrCli;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, package_directory, recorded, start_service_with_herdr_cli_and_home};
use tempfile::TempDir;

const FAKE_HERDR: &str = "fake-herdr";
const JOURNAL: &str = ".purrdr/agent-integration/journal.json";

// MARK: - 假的 herdr CLI

fn fixture(name: &str) -> Value {
    let path = package_directory()
        .join("../../fixtures/herdr-0.9.5/integration-cli")
        .join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))).unwrap()
}

/// 把錄下的輸出照樣印出，回結束碼。
fn replay(recorded: &Value, home: &str) -> i32 {
    let fill = |text: &str| text.replace("{HOME}", home).replace("{XDG}", &format!("{home}/xdg"));
    print!("{}", fill(recorded["stdout"].as_str().unwrap()));
    eprint!("{}", fill(recorded["stderr"].as_str().unwrap()));
    recorded["code"].as_i64().unwrap() as i32
}

/// `fake-herdr <資料夾> <家目錄> integration status|install|uninstall [target]`。
fn fake_herdr(arguments: &[String]) -> i32 {
    let directory = PathBuf::from(&arguments[0]);
    let home = arguments[1].clone();
    let herdr_arguments = &arguments[2..];
    let mut calls = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("calls")).unwrap();
    writeln!(calls, "{}", herdr_arguments.join(" ")).unwrap();
    if directory.join("old-herdr").exists() {
        return replay(&fixture("old-herdr.unknown-command"), &home);
    }
    let state_file = |target: &str| directory.join("state").join(target);
    match herdr_arguments {
        [integration, status] if integration == "integration" && status == "status" => {
            if let Ok(case) = std::fs::read_to_string(directory.join("fail-status")) {
                return replay(&fixture(case.trim()), &home);
            }
            let omitted = std::fs::read_to_string(directory.join("omit")).unwrap_or_default();
            let recorded = fixture("status.not-installed");
            let mut stdout = String::new();
            for line in recorded["stdout"].as_str().unwrap().lines() {
                let target = line.split([':', ' ']).next().unwrap();
                if omitted.split_whitespace().any(|name| name == target) {
                    continue;
                }
                let path = &line[line.rfind(" (").unwrap()..];
                match std::fs::read_to_string(state_file(target)) {
                    Ok(state) => {
                        let words: Vec<&str> = state.split_whitespace().collect();
                        let described = match words.as_slice() {
                            ["current", version] => format!("current (v{version})"),
                            ["outdated", version, latest] => format!("outdated (v{version} < v{latest})"),
                            ["legacy", latest] => format!("outdated (legacy < v{latest})"),
                            other => panic!("不認得的假狀態 {other:?}"),
                        };
                        let label = line.split(':').next().unwrap();
                        stdout += &format!("{label}: {described}{path}\n");
                    }
                    Err(_) => {
                        stdout += line;
                        stdout += "\n";
                    }
                }
            }
            print!("{}", stdout.replace("{HOME}", &home).replace("{XDG}", &format!("{home}/xdg")));
            0
        }
        [integration, action, target] if integration == "integration" && (action == "install" || action == "uninstall") => {
            if action == "install" {
                if let Ok(case) = std::fs::read_to_string(directory.join("fail-install")) {
                    return replay(&fixture(case.trim()), &home);
                }
                std::fs::create_dir_all(directory.join("state")).unwrap();
                std::fs::write(state_file(target), "current 11").unwrap();
                return replay(&fixture(&format!("install.{target}.ok")), &home);
            }
            let _ = std::fs::remove_file(state_file(target));
            replay(&fixture(&format!("uninstall.{target}.ok")), &home)
        }
        other => {
            eprintln!("unexpected: {other:?}");
            2
        }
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
    async fn start() -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let fake = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let cli = HerdrCli::at_path(
            std::env::current_exe().unwrap(),
            vec![
                FAKE_HERDR.to_owned(),
                fake.path().to_string_lossy().into_owned(),
                home.path().to_string_lossy().into_owned(),
            ],
        );
        let service = start_service_with_herdr_cli_and_home(herdr.socket.clone(), cli, home.path().to_owned()).await;
        Harness {
            _herdr: herdr,
            fake,
            home,
            service,
        }
    }

    /// herdr 不存在(執行檔路徑指到沒有的檔案)。
    async fn start_without_herdr() -> Harness {
        let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
        let fake = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let cli = HerdrCli::at_path(fake.path().join("no-such-herdr"), Vec::new());
        let service = start_service_with_herdr_cli_and_home(herdr.socket.clone(), cli, home.path().to_owned()).await;
        Harness {
            _herdr: herdr,
            fake,
            home,
            service,
        }
    }

    async fn send(&self, message: Value) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        client.request(hello()).await;
        client.request(message).await
    }

    async fn send_read_only(&self, message: Value) -> Value {
        let device = self.service.pair_device("借出的 iPad", true);
        let mut client = TestClient::connect_with_token(&self.service, Some(&device.device_token)).await;
        client.request(hello()).await;
        client.request(message).await
    }

    /// 假 herdr 收到的指令(不含 `fake-herdr <資料夾> <家目錄>`)。
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// 只看會改東西的呼叫(install／uninstall)。
    fn writes(&self) -> Vec<String> {
        self.calls().into_iter().filter(|call| !call.ends_with("status")).collect()
    }

    fn set_state(&self, target: &str, state: &str) {
        std::fs::create_dir_all(self.fake.path().join("state")).unwrap();
        std::fs::write(self.fake.path().join("state").join(target), state).unwrap();
    }

    fn mark(&self, name: &str, contents: &str) {
        std::fs::write(self.fake.path().join(name), contents).unwrap();
    }

    fn journal(&self) -> Option<Value> {
        std::fs::read_to_string(self.home.path().join(JOURNAL))
            .ok()
            .map(|text| serde_json::from_str(&text).unwrap())
    }

    fn journal_agents(&self) -> Vec<String> {
        self.journal()
            .map(|journal| {
                journal["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entry| entry["agent"].as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 家目錄裡所有檔案(相對路徑),不含 herdr 假狀態。
    fn home_files(&self) -> Vec<String> {
        let mut files = Vec::new();
        collect(self.home.path(), self.home.path(), &mut files);
        files.sort();
        files
    }
}

fn collect(root: &Path, directory: &Path, files: &mut Vec<String>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, files);
        } else {
            files.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h1", "protocol_version": 1, "app_version": "0.56.0"})
}

fn status() -> Value {
    json!({"type": "agent_integration.status", "request_id": "s1"})
}

fn install(agent: &str) -> Value {
    json!({"type": "agent_integration.install", "request_id": "i1", "agent": agent})
}

fn restore(agent: &str) -> Value {
    json!({"type": "agent_integration.restore", "request_id": "r1", "agent": agent})
}

fn integration_of<'a>(reply: &'a Value, agent: &str) -> &'a Value {
    reply["integrations"]
        .as_array()
        .unwrap_or_else(|| panic!("不是 status 回應:{reply}"))
        .iter()
        .find(|entry| entry["agent"] == agent)
        .unwrap_or_else(|| panic!("沒有 {agent}:{reply}"))
}

// MARK: - 狀態

async fn status_reports_each_state_with_versions_and_home_relative_paths() {
    let harness = Harness::start().await;
    harness.set_state("claude", "outdated 3 11");
    harness.set_state("codex", "current 10");
    harness.set_state("grok", "legacy 3");
    harness.mark("omit", "omp");

    let reply = harness.send(status()).await;

    assert_eq!(reply["type"], "agent_integration.status.result", "{reply}");
    assert_eq!(
        integration_of(&reply, "claude"),
        &json!({"agent": "claude", "state": "outdated", "version": 3, "latest_version": 11, "path": ".claude/hooks/herdr-agent-state.sh", "installed_by_purrdr": false})
    );
    assert_eq!(
        integration_of(&reply, "codex"),
        &json!({"agent": "codex", "state": "current", "version": 10, "latest_version": 10, "path": ".codex/herdr-agent-state.sh", "installed_by_purrdr": false})
    );
    assert_eq!(
        integration_of(&reply, "grok"),
        &json!({"agent": "grok", "state": "outdated", "latest_version": 3, "path": ".grok/hooks/herdr-agent-state.sh", "installed_by_purrdr": false})
    );
    assert_eq!(
        integration_of(&reply, "pi"),
        &json!({"agent": "pi", "state": "not_installed", "path": ".pi/agent/extensions/herdr-agent-state.ts", "installed_by_purrdr": false})
    );
    // herdr 列出但 Purrdr 沒有對應名稱的，用 herdr 的整合名稱(含括號標註的 letta (experimental))。
    assert_eq!(integration_of(&reply, "letta")["state"], "not_installed");
    // antigravity-cli 對應協定的 agy。
    assert_eq!(integration_of(&reply, "agy")["path"], ".gemini/config/hooks/herdr-agent-state.sh");
    // herdr 沒列出的(這裡是 omp)是 unsupported。
    assert_eq!(
        integration_of(&reply, "omp"),
        &json!({"agent": "omp", "state": "unsupported", "installed_by_purrdr": false})
    );
    assert!(harness.writes().is_empty(), "{:?}", harness.calls());
}

async fn status_is_available_to_read_only_devices_and_changes_nothing() {
    let harness = Harness::start().await;

    let reply = harness.send_read_only(status()).await;

    assert_eq!(reply["type"], "agent_integration.status.result", "{reply}");
    assert!(harness.home_files().is_empty(), "{:?}", harness.home_files());
}

async fn status_without_herdr_is_a_classified_error() {
    let harness = Harness::start_without_herdr().await;

    let reply = harness.send(status()).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "agent_integration_herdr_not_found", "{reply}");
}

async fn status_from_a_herdr_without_integration_commands_says_it_is_too_old() {
    let harness = Harness::start().await;
    harness.mark("old-herdr", "");

    let reply = harness.send(status()).await;

    assert_eq!(reply["code"], "agent_integration_herdr_too_old", "{reply}");
    assert_eq!(reply["minimum_herdr_version"], "0.7.2", "{reply}");
}

async fn installed_by_purrdr_follows_the_install_record_not_the_state() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    harness.set_state("codex", "current 10");

    let reply = harness.send(status()).await;

    assert_eq!(integration_of(&reply, "claude")["installed_by_purrdr"], true, "{reply}");
    assert_eq!(integration_of(&reply, "codex")["installed_by_purrdr"], false, "{reply}");
}

// MARK: - 安裝

async fn install_runs_herdr_and_returns_the_new_state_with_restart_required() {
    let harness = Harness::start().await;

    let reply = harness.send(install("claude")).await;

    assert_eq!(
        reply,
        json!({
            "type": "agent_integration.install.result", "request_id": "i1", "restart_required": true,
            "integration": {"agent": "claude", "state": "current", "version": 11, "latest_version": 11, "path": ".claude/hooks/herdr-agent-state.sh", "installed_by_purrdr": true},
        })
    );
    assert_eq!(harness.writes(), ["integration install claude"]);
    assert_eq!(harness.journal_agents(), ["claude"]);
    let journal = harness.journal().unwrap();
    assert_eq!(journal["entries"][0]["before_state"], "not_installed", "{journal}");
}

async fn install_maps_agy_to_the_antigravity_cli_target() {
    let harness = Harness::start().await;

    let reply = harness.send(install("agy")).await;

    assert_eq!(reply["type"], "agent_integration.install.result", "{reply}");
    assert_eq!(harness.writes(), ["integration install antigravity-cli"]);
    assert_eq!(reply["integration"]["agent"], "agy");
}

async fn install_refuses_agents_outside_the_known_list_without_running_herdr() {
    let harness = Harness::start().await;

    for agent in ["", "nosuch", "claude; rm -rf ~", "../claude", "antigravity-cli", "letta"] {
        let reply = harness.send(install(agent)).await;
        assert_eq!(reply["code"], "invalid_message", "{agent}:{reply}");
        let reply = harness.send(restore(agent)).await;
        assert_eq!(reply["code"], "invalid_message", "{agent}:{reply}");
    }
    assert!(harness.calls().is_empty(), "{:?}", harness.calls());
}

async fn install_and_restore_are_refused_for_read_only_devices_without_running_herdr() {
    let harness = Harness::start().await;

    let installing = harness.send_read_only(install("claude")).await;
    let restoring = harness.send_read_only(restore("claude")).await;

    assert_eq!(installing["code"], "read_only_device", "{installing}");
    assert_eq!(restoring["code"], "read_only_device", "{restoring}");
    assert!(harness.calls().is_empty(), "{:?}", harness.calls());
    assert!(harness.home_files().is_empty());
}

/// 每種失敗:錯誤碼可分類、家目錄沒有半套的安裝紀錄。
async fn install_failures_are_classified_and_leave_no_record() {
    let cases = [
        ("install.claude.missing-agent", "agent_integration_agent_not_found", "directory not found"),
        ("install.unknown-target", "agent_integration_unsupported", "unknown integration target"),
        ("install.claude.permission-denied", "agent_integration_permission_denied", "Permission denied"),
        ("install.claude.invalid-settings", "agent_integration_failed", "failed to parse"),
        ("old-herdr.unknown-command", "agent_integration_herdr_too_old", "unknown command"),
    ];
    for (case, code, excerpt) in cases {
        let harness = Harness::start().await;
        harness.mark("fail-install", case);

        let reply = harness.send(install("claude")).await;

        assert_eq!(reply["type"], "error", "{case}:{reply}");
        assert_eq!(reply["code"], code, "{case}:{reply}");
        assert_eq!(reply["request_id"], "i1");
        assert!(reply["message"].as_str().unwrap().contains(excerpt), "{case}:{reply}");
        assert!(harness.journal().is_none(), "{case}:失敗不留安裝紀錄");
        assert!(harness.home_files().is_empty(), "{case}:{:?}", harness.home_files());
    }
}

async fn failure_message_is_a_safe_summary_of_herdrs_output() {
    let harness = Harness::start().await;
    harness.mark("fail-install", "install.claude.invalid-settings");

    let reply = harness.send(install("claude")).await;

    let message = reply["message"].as_str().unwrap();
    let home = harness.home.path().to_string_lossy().into_owned();
    // 家目錄換成 ~(不外洩主機的使用者名稱與路徑)，原因仍在。
    assert!(!message.contains(&home), "{message}");
    assert!(message.contains("~/.claude/settings.json"), "{message}");
    assert!(message.contains("key must be a string"), "{message}");
}

async fn failed_install_of_an_agent_does_not_disturb_an_existing_record() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    harness.mark("fail-install", "install.claude.permission-denied");

    let reply = harness.send(install("claude")).await;

    assert_eq!(reply["code"], "agent_integration_permission_denied", "{reply}");
    assert_eq!(harness.journal_agents(), ["claude"]);
}

async fn failing_state_query_after_a_failed_install_is_not_swallowed() {
    let harness = Harness::start().await;
    harness.mark("fail-status", "status.unknown-argument");

    let reply = harness.send(install("claude")).await;

    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], "agent_integration_failed", "{reply}");
    assert!(harness.writes().is_empty(), "狀態都查不到就不要動手:{:?}", harness.calls());
}

// MARK: - 還原

async fn restore_removes_an_integration_purrdr_installed() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;

    let reply = harness.send(restore("claude")).await;

    assert_eq!(
        reply,
        json!({
            "type": "agent_integration.restore.result", "request_id": "r1", "restored": true,
            "integration": {"agent": "claude", "state": "not_installed", "path": ".claude/hooks/herdr-agent-state.sh", "installed_by_purrdr": false},
        })
    );
    assert_eq!(harness.writes(), ["integration install claude", "integration uninstall claude"]);
    assert!(harness.journal_agents().is_empty());
}

async fn restore_leaves_an_integration_the_user_installed_before_purrdr() {
    for before in ["current 11", "outdated 3 11"] {
        let harness = Harness::start().await;
        harness.set_state("claude", before);
        harness.send(install("claude")).await;

        let reply = harness.send(restore("claude")).await;

        assert_eq!(reply["restored"], false, "{before}:{reply}");
        assert_eq!(reply["reason"], "user_installed", "{before}:{reply}");
        assert_eq!(reply["integration"]["state"], "current", "{before}:{reply}");
        assert_eq!(harness.writes(), ["integration install claude"], "{before}:不可呼叫 uninstall");
        assert!(harness.journal_agents().is_empty(), "{before}:紀錄一併清掉，之後不再當作 Purrdr 裝的");
    }
}

async fn restore_without_a_record_never_touches_what_the_user_installed() {
    let harness = Harness::start().await;
    harness.set_state("claude", "current 11");

    let reply = harness.send(restore("claude")).await;

    assert_eq!(reply["restored"], false, "{reply}");
    assert_eq!(reply["reason"], "not_installed_by_purrdr", "{reply}");
    assert_eq!(reply["integration"]["state"], "current", "{reply}");
    assert!(harness.calls().iter().all(|call| !call.contains("uninstall")), "{:?}", harness.calls());
}

async fn reinstalling_keeps_the_state_from_before_purrdrs_first_install() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    harness.send(install("claude")).await;

    let reply = harness.send(restore("claude")).await;

    // 第二次安裝時整合已經在(是 Purrdr 裝的),不能把「裝之前不存在」覆蓋成「已安裝」。
    assert_eq!(reply["restored"], true, "{reply}");
    assert_eq!(harness.journal_agents().len(), 0);
}

async fn restoring_one_agent_keeps_the_record_of_the_others() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    harness.send(install("codex")).await;

    harness.send(restore("claude")).await;

    assert_eq!(harness.journal_agents(), ["codex"]);
    let reply = harness.send(status()).await;
    assert_eq!(integration_of(&reply, "codex")["installed_by_purrdr"], true, "{reply}");
}

async fn restore_after_the_user_removed_it_themselves_only_clears_the_record() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    std::fs::remove_file(harness.fake.path().join("state/claude")).unwrap();

    let reply = harness.send(restore("claude")).await;

    assert_eq!(reply["type"], "agent_integration.restore.result", "{reply}");
    assert_eq!(reply["restored"], false, "{reply}");
    assert!(harness.journal_agents().is_empty());
    assert_eq!(harness.writes(), ["integration install claude"]);
}

async fn restore_failure_is_classified_and_keeps_the_record() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    harness.mark("old-herdr", "");

    let reply = harness.send(restore("claude")).await;

    assert_eq!(reply["code"], "agent_integration_herdr_too_old", "{reply}");
    assert_eq!(harness.journal_agents(), ["claude"]);
}

async fn install_and_restore_are_audited_as_writes() {
    let harness = Harness::start().await;
    harness.send(install("claude")).await;
    harness.send(restore("claude")).await;

    let audit = harness.service.audit_log();

    assert!(audit.contains("agent_integration.install"), "{audit}");
    assert!(audit.contains("agent_integration.restore"), "{audit}");
}

// MARK: - 執行

type TestCase = (&'static str, fn() -> Pin<Box<dyn Future<Output = ()>>>);

macro_rules! cases {
    ($($name:ident),* $(,)?) => {
        vec![$((stringify!($name), (|| Box::pin($name())) as fn() -> Pin<Box<dyn Future<Output = ()>>>)),*]
    };
}

fn tests() -> Vec<TestCase> {
    cases![
        status_reports_each_state_with_versions_and_home_relative_paths,
        status_is_available_to_read_only_devices_and_changes_nothing,
        status_without_herdr_is_a_classified_error,
        status_from_a_herdr_without_integration_commands_says_it_is_too_old,
        installed_by_purrdr_follows_the_install_record_not_the_state,
        install_runs_herdr_and_returns_the_new_state_with_restart_required,
        install_maps_agy_to_the_antigravity_cli_target,
        install_refuses_agents_outside_the_known_list_without_running_herdr,
        install_and_restore_are_refused_for_read_only_devices_without_running_herdr,
        install_failures_are_classified_and_leave_no_record,
        failure_message_is_a_safe_summary_of_herdrs_output,
        failed_install_of_an_agent_does_not_disturb_an_existing_record,
        failing_state_query_after_a_failed_install_is_not_swallowed,
        restore_removes_an_integration_purrdr_installed,
        restore_leaves_an_integration_the_user_installed_before_purrdr,
        restore_without_a_record_never_touches_what_the_user_installed,
        reinstalling_keeps_the_state_from_before_purrdrs_first_install,
        restoring_one_agent_keeps_the_record_of_the_others,
        restore_after_the_user_removed_it_themselves_only_clears_the_record,
        restore_failure_is_classified_and_keeps_the_record,
        install_and_restore_are_audited_as_writes,
    ]
}

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some(FAKE_HERDR) {
        return std::process::ExitCode::from(fake_herdr(&arguments[1..]) as u8);
    }
    // cargo test 傳進來的篩選字(不是 `--` 開頭的參數)。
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

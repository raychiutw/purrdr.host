//! 主機上裝了哪些 Agent 工具不一定(raychiutw/purrdr.host#543、ADR-0042):同一組行為跑五種情境。
//! herdr 是假 socket 或完全沒裝;Orca 是記憶體來源;檔案與 session 都在暫存資料夾。

use crate::support;

use std::path::Path;
use std::sync::Arc;

use purrdr_host_service::agent_source::{SourceSession, Unavailable};
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::transcript::claude_project_folder;
use purrdr_host_service::update::AgentActivity;
use serde_json::{Value, json};
use support::memory_source::{MemorySource, session};
use support::{FakeHerdr, HANG_LIMIT, TestClient, TestHostService, recorded, start_service_for_host, unique_socket};
use tempfile::TempDir;

const SESSION_ID: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Orca {
    Absent,
    Connected,
    Disconnected,
}

#[derive(Debug, Clone, Copy)]
struct Scenario {
    herdr: bool,
    orca: Orca,
}

struct Host {
    scenario: Scenario,
    service: TestHostService,
    client: TestClient,
    home: TempDir,
    project: TempDir,
    _herdr: Option<FakeHerdr>,
}

impl Host {
    async fn start(scenario: Scenario) -> Host {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let herdr = match scenario.herdr {
            true => Some(
                FakeHerdr::start(vec![
                    ("ping", recorded("ping.ndjson")),
                    ("session.snapshot", recorded("session.snapshot.ndjson")),
                    ("events.subscribe", recorded("events.subscribe.started.ndjson")),
                ])
                .await,
            ),
            false => None,
        };
        let socket = herdr.as_ref().map_or_else(unique_socket, |herdr| herdr.socket.clone());
        let cli = HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new());
        let orca = (scenario.orca != Orca::Absent).then(|| {
            let working = SourceSession {
                cwd: Some(project.path().to_str().unwrap().to_owned()),
                status: purrdr_host_service::protocol::AgentStatus::Working,
                agent_session_id: Some(SESSION_ID.to_owned()),
                ..session("chat-1")
            };
            let source = MemorySource::new("orca", "Orca", vec![working]);
            if scenario.orca == Orca::Disconnected {
                source.unavailable(Unavailable::ReconnectRequired);
            }
            source
        });
        let sources = orca
            .iter()
            .map(|source| source.clone() as Arc<dyn purrdr_host_service::agent_source::AgentSource>)
            .collect();
        let service = start_service_for_host(socket, cli, sources, home.path().to_owned()).await;
        let mut client = TestClient::connect(&service).await;
        let welcome = client
            .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
                            "accepts_agent_sources": true, "accepts_herdr_state": true}))
            .await;
        assert_eq!(welcome["type"], "welcome", "{welcome}");
        let mut host = Host {
            scenario,
            service,
            client,
            home,
            project,
            _herdr: herdr,
        };
        host.wait_for_orca().await;
        host
    }

    async fn wait_for_orca(&mut self) {
        let state = match self.scenario.orca {
            Orca::Absent => return,
            Orca::Connected => "available",
            Orca::Disconnected => "reconnect_required",
        };
        wait_for_state(&mut self.client, state).await;
    }

    async fn request(&mut self, message: Value) -> Value {
        self.client.request(message).await
    }
}

/// 來源的清單是背景觀看到的,問到它回報為止。
async fn wait_for_state(client: &mut TestClient, state: &str) {
    tokio::time::timeout(HANG_LIMIT, async {
        while client.request(json!({"type": "agents.list", "request_id": "wait"})).await["agent_sources"][0]["state"] != state {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("Orca 來源沒有回報");
}

async fn agents_list(scenario: Scenario) {
    let mut host = Host::start(scenario).await;

    let list = host.request(json!({"type": "agents.list", "request_id": "list"})).await;

    assert_eq!(list["type"], "agents.list.result", "{list}");
    let agents = list["agents"].as_array().unwrap();
    let from_herdr = agents.iter().filter(|agent| agent.get("source").is_none()).count();
    assert_eq!(from_herdr, if scenario.herdr { 3 } else { 0 }, "{list}");
    assert_eq!(agents.len() - from_herdr, usize::from(scenario.orca == Orca::Connected), "{list}");
    let herdr_state = (!scenario.herdr).then_some("not_installed");
    assert_eq!(list["herdr_state"].as_str(), herdr_state, "{list}");
}

fn write_session(home: &Path, project: &str) {
    let folder = home.join(".claude").join("projects").join(claude_project_folder(project));
    std::fs::create_dir_all(&folder).unwrap();
    let line = json!({"type": "user", "cwd": project, "message": {"role": "user", "content": "繼續"}});
    std::fs::write(folder.join(format!("{SESSION_ID}.jsonl")), format!("{line}\n")).unwrap();
}

async fn sessions_list_leaves_out_what_a_source_is_running(scenario: Scenario) {
    let mut host = Host::start(scenario).await;
    write_session(host.home.path(), "/Users/demo/Projects/garden-journal");

    let reply = host.request(json!({"type": "sessions.list", "request_id": "sessions"})).await;

    assert_eq!(reply["type"], "sessions.list.result", "{reply}");
    let listed = usize::from(scenario.orca != Orca::Connected);
    assert_eq!(reply["sessions"].as_array().unwrap().len(), listed, "{reply}");
    let unknown = (scenario.orca == Orca::Disconnected).then_some(true);
    assert_eq!(reply["running_unknown"].as_bool(), unknown, "{reply}");
}

async fn files_and_git_follow_the_folders_sources_report(scenario: Scenario) {
    let mut host = Host::start(scenario).await;
    gix::init(host.project.path()).unwrap();
    let file = host.project.path().join("notes.md");
    std::fs::write(&file, "hello").unwrap();
    let cwd = host.project.path().to_str().unwrap().to_owned();

    let stat = host
        .request(json!({"type": "file.stat", "request_id": "stat", "path": file.to_str().unwrap()}))
        .await;
    let status = host.request(json!({"type": "git.status", "request_id": "git", "cwd": cwd})).await;

    if scenario.orca == Orca::Connected {
        assert_eq!(stat["status"], "file", "{stat}");
        assert_eq!(status["type"], "git.status.result", "{status}");
    } else {
        assert_eq!(stat["status"], "denied", "{stat}");
        assert_eq!(status["code"], "cwd_not_allowed", "{status}");
    }
}

async fn the_busy_check_covers_every_source(scenario: Scenario) {
    let host = Host::start(scenario).await;
    let mut activity = host.service.service.agent_activity();

    let busy = tokio::task::spawn_blocking(move || activity.has_working_agent()).await.unwrap();

    // 錄製的 herdr 快照與 Orca 那個 Agent 都在工作;Orca 連不上時不知道,不當成閒置。
    assert_eq!(busy, scenario.herdr || scenario.orca != Orca::Absent);
}

macro_rules! scenarios {
    ($($name:ident: $herdr:expr, $orca:ident;)*) => {$(
        mod $name {
            use super::*;

            const SCENARIO: Scenario = Scenario { herdr: $herdr, orca: Orca::$orca };

            #[tokio::test]
            async fn agents_list() {
                super::agents_list(SCENARIO).await;
            }

            #[tokio::test]
            async fn sessions_list_leaves_out_what_a_source_is_running() {
                super::sessions_list_leaves_out_what_a_source_is_running(SCENARIO).await;
            }

            #[tokio::test]
            async fn files_and_git_follow_the_folders_sources_report() {
                super::files_and_git_follow_the_folders_sources_report(SCENARIO).await;
            }

            #[tokio::test]
            async fn the_busy_check_covers_every_source() {
                super::the_busy_check_covers_every_source(SCENARIO).await;
            }
        }
    )*};
}

scenarios! {
    both: true, Connected;
    herdr_only: true, Absent;
    orca_only: false, Connected;
    orca_not_connected: false, Disconnected;
    none: false, Absent;
}

/// 放寬只限對話所在的資料夾:來源回報這些位置時,檔案與 Git 都不放行。
#[derive(Debug, Clone, Copy)]
enum Unsafe {
    Home,
    AboveHome,
    Root,
    Excluded,
    OnAnotherComputer,
    #[cfg(unix)]
    LinkToHome,
}

async fn a_folder_reported_by_a_source_is_refused(case: Unsafe) {
    let outer = tempfile::tempdir().unwrap();
    let home = outer.path().join("home");
    let excluded = home.join(".ssh");
    std::fs::create_dir_all(&excluded).unwrap();
    for folder in [outer.path(), &home, &excluded] {
        gix::init(folder).unwrap();
    }
    let file = match case {
        Unsafe::Excluded => excluded.join("notes.md"),
        _ => home.join("notes.md"),
    };
    std::fs::write(&file, "secret").unwrap();
    let cwd = match case {
        Unsafe::Home => home.clone(),
        Unsafe::AboveHome => outer.path().to_owned(),
        Unsafe::Root => home.ancestors().last().unwrap().to_owned(),
        Unsafe::Excluded => excluded.clone(),
        Unsafe::OnAnotherComputer => home.join("project"),
        #[cfg(unix)]
        Unsafe::LinkToHome => {
            let link = outer.path().join("link");
            std::os::unix::fs::symlink(&home, &link).unwrap();
            link
        }
    };
    let file = match case {
        Unsafe::OnAnotherComputer => {
            std::fs::create_dir_all(&cwd).unwrap();
            gix::init(&cwd).unwrap();
            std::fs::write(cwd.join("notes.md"), "secret").unwrap();
            cwd.join("notes.md")
        }
        #[cfg(unix)]
        Unsafe::LinkToHome => cwd.join("notes.md"),
        _ => file,
    };
    let cwd = cwd.to_str().unwrap().to_owned();
    let source = MemorySource::new(
        "orca",
        "Orca",
        vec![SourceSession {
            cwd: Some(cwd.clone()),
            runs_here: !matches!(case, Unsafe::OnAnotherComputer),
            ..session("chat-1")
        }],
    );
    let cli = HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new());
    let service = start_service_for_host(unique_socket(), cli, vec![source], home).await;
    let mut client = TestClient::connect(&service).await;
    let welcome = client
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true, "accepts_herdr_state": true}))
        .await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    wait_for_state(&mut client, "available").await;

    let stat = client
        .request(json!({"type": "file.stat", "request_id": "stat", "path": file.to_str().unwrap()}))
        .await;
    let status = client.request(json!({"type": "git.status", "request_id": "git", "cwd": cwd})).await;

    assert_eq!(stat["status"], "denied", "{case:?}: {stat}");
    assert_eq!(status["code"], "cwd_not_allowed", "{case:?}: {status}");
}

macro_rules! refused_folders {
    ($($(#[$only:meta])? $name:ident: $case:ident;)*) => {$(
        $(#[$only])?
        #[tokio::test]
        async fn $name() {
            a_folder_reported_by_a_source_is_refused(Unsafe::$case).await;
        }
    )*};
}

refused_folders! {
    the_home_folder_is_refused: Home;
    a_folder_above_home_is_refused: AboveHome;
    the_root_folder_is_refused: Root;
    an_excluded_folder_is_refused: Excluded;
    a_folder_of_an_agent_on_another_computer_is_refused: OnAnotherComputer;
    #[cfg(unix)]
    a_link_to_the_home_folder_is_refused: LinkToHome;
}

const DEVICE: &str = "6f1c2a9e-iphone";

fn push_install() -> Value {
    json!({"type": "push.install", "request_id": "install", "device_id": DEVICE,
           "pairing": {"endpoint": "https://push.example.com/v1/push",
                       "key": "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"}})
}

async fn push_is_turned_on_queried_and_turned_off_without_herdr(scenario: Scenario) {
    let mut host = Host::start(scenario).await;
    let pairing = host.home.path().join(".purrdr").join(format!("push-{DEVICE}")).join("pairing");

    let installed = host.request(push_install()).await;
    assert!(pairing.is_file(), "{installed}");
    let status = host.request(json!({"type": "push.status", "request_id": "status", "device_id": DEVICE})).await;
    let muted = host
        .request(json!({"type": "push.update_muted", "request_id": "muted", "device_id": DEVICE, "muted": []}))
        .await;
    let removed = host.request(json!({"type": "push.remove", "request_id": "remove", "device_id": DEVICE})).await;

    for (reply, paired) in [(&installed, true), (&status, true), (&muted, true), (&removed, false)] {
        assert_eq!(reply["paired"], paired, "{reply}");
        assert_eq!(reply["plugin_installed"], false, "{reply}");
    }
    assert_eq!(status["direct_push"], true, "{status}");
    assert!(!pairing.exists());
}

async fn enabling_agents_leaves_herdr_settings_alone(scenario: Scenario) {
    let mut host = Host::start(scenario).await;
    for folder in [".claude", ".codex"] {
        std::fs::create_dir_all(host.home.path().join(folder)).unwrap();
    }

    for (agent, items) in [
        ("claude", ["agent_integration", "claude_hook"]),
        ("codex", ["agent_integration", "codex_pane_title"]),
    ] {
        let reply = host
            .request(json!({"type": "agent_activation.enable", "request_id": agent, "agent": agent}))
            .await;
        let enabled = reply["agents"].as_array().unwrap().iter().find(|entry| entry["agent"] == agent).unwrap();
        let expected: Vec<Value> = items.iter().map(|item| json!({"item": item, "state": "not_applicable"})).collect();
        assert_eq!(enabled["items"], json!(expected), "{reply}");
    }

    assert!(!host.home.path().join(".claude/settings.json").exists());
    assert!(!host.home.path().join(".codex/config.toml").exists());
}

macro_rules! scenarios_without_herdr {
    ($($name:ident: $orca:ident;)*) => {$(
        mod $name {
            use super::*;

            const SCENARIO: Scenario = Scenario { herdr: false, orca: Orca::$orca };

            #[tokio::test]
            async fn push_is_turned_on_queried_and_turned_off() {
                super::push_is_turned_on_queried_and_turned_off_without_herdr(SCENARIO).await;
            }

            #[tokio::test]
            async fn enabling_agents_leaves_herdr_settings_alone() {
                super::enabling_agents_leaves_herdr_settings_alone(SCENARIO).await;
            }
        }
    )*};
}

mod without_herdr_at_all {
    use super::*;

    scenarios_without_herdr! {
        orca_only: Connected;
        orca_not_connected: Disconnected;
        none: Absent;
    }
}

/// 開通知時沒有 herdr、之後才裝好:回報外掛還沒裝,主機服務自己直接送。
#[cfg(unix)]
#[tokio::test]
async fn a_herdr_installed_after_pairing_reports_the_plugin_as_not_installed() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let program = home.path().join("herdr");
    let cli = HerdrCli::at_path(program.clone(), Vec::new());
    let service = start_service_for_host(unique_socket(), cli, Vec::new(), home.path().to_owned()).await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true}))
        .await;
    let installed = client.request(push_install()).await;
    assert_eq!(installed["paired"], true, "{installed}");

    std::fs::write(&program, "#!/bin/sh\necho '{\"result\":{\"plugins\":[],\"type\":\"plugin_list\"}}'\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let status = client
        .request(json!({"type": "push.status", "request_id": "status", "device_id": DEVICE}))
        .await;

    assert_eq!(status["paired"], true, "{status}");
    assert_eq!(status["plugin_installed"], false, "{status}");
    assert_eq!(status["direct_push"], true, "{status}");
}

/// 裝了 herdr 卻連不上、又沒有其他來源:照舊回報錯誤。
#[tokio::test]
async fn an_installed_herdr_that_is_not_running_is_still_an_error() {
    let home = tempfile::tempdir().unwrap();
    let cli = HerdrCli::at_path(std::env::current_exe().unwrap(), Vec::new());
    let service = start_service_for_host(unique_socket(), cli, Vec::new(), home.path().to_owned()).await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true}))
        .await;

    let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;

    assert_eq!(list["code"], "herdr_unavailable", "{list}");
}

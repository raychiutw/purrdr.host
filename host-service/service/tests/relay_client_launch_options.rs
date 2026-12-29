//! 以 client 讀取模型、推理強度與權限模式的選項,並在啟動 Agent 時指定。對面是行程內真的主機服務,選項取自暫存家目錄裡的目錄檔。

use crate::support;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{AgentKind, AgentLaunch, Error, LaunchModel, LaunchOptions, PermissionMode};
use serde_json::json;
use support::relay_host::{RelayHost, Way, within};
use tempfile::TempDir;

use crate::agent_start_arguments::management_command;
use crate::launch_options::claude_home;
use crate::relay_client_new_chat::{herdr_for_launching, new_tab, ready_agent, sent};

async fn host_with_models() -> (RelayHost, TempDir) {
    host_with(claude_home(&json!({"model": "opus", "effortLevel": "high"}))).await
}

async fn host_with(home: TempDir) -> (RelayHost, TempDir) {
    let transcripts = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let configure = move |config| HostServiceConfig {
        transcripts: transcripts.clone(),
        ..config
    };
    (RelayHost::start_with(herdr_for_launching().await, configure).await, home)
}

fn kind(name: &str) -> AgentKind {
    AgentKind::from(name.to_owned())
}

fn model<'a>(options: &'a LaunchOptions, name: &str) -> &'a LaunchModel {
    options.models.iter().find(|model| model.name == name).unwrap()
}

async fn the_models_and_efforts_of_an_agent_are_listed_with_their_defaults(way: Way) {
    let (host, _home) = host_with_models().await;
    let connection = host.connect_read_only(way).await;

    let options = within(connection.launch_options(&kind("claude"))).await.unwrap();

    let names: Vec<&str> = options.models.iter().map(|model| model.name.as_str()).collect();
    assert_eq!(names, ["Opus 5.5", "Sonnet 5.5", "Haiku 4.5"]);
    assert_eq!(options.default_model.as_ref(), Some(&model(&options, "Opus 5.5").id));
    let opus = model(&options, "Opus 5.5");
    let efforts: Vec<_> = opus.efforts.iter().map(|effort| (effort.id.as_str(), effort.badge.as_deref())).collect();
    assert_eq!(
        efforts,
        [("low", None), ("medium", Some("Recommended")), ("high", None), ("xhigh", None), ("max", None)]
    );
    assert_eq!(opus.default_effort.as_deref(), Some("high"));
    let haiku = model(&options, "Haiku 4.5");
    assert_eq!((haiku.efforts.len(), haiku.default_effort.as_ref()), (0, None));
    assert!(options.resume_with_model && options.resume_with_effort);
}

async fn an_agent_is_started_with_the_chosen_model_and_effort(way: Way) {
    let (host, _home) = host_with_models().await;
    let connection = host.connect(way).await;
    let options = within(connection.launch_options(&kind("claude"))).await.unwrap();
    let sonnet = model(&options, "Sonnet 5.5");
    let plain = AgentLaunch::new(&new_tab(&connection).await, &kind("claude")).unwrap();

    ready_agent(&connection, &plain).await;
    let chosen = plain.with_options(Some(sonnet), Some(&sonnet.efforts[0])).unwrap();
    ready_agent(&connection, &chosen).await;

    let started = sent(&host.herdr, "agent.start");
    assert_eq!(started.len(), 2, "換了選項就是另一次啟動");
    assert_eq!(started[0].get("args"), None, "沒選就用主機的預設");
    assert_eq!(started[1]["args"], json!(["--model", sonnet.id, "--effort", "low"]));
}

async fn options_that_cannot_be_used_say_why(way: Way) {
    let (host, home) = host_with_models().await;
    let connection = host.connect(way).await;
    let options = within(connection.launch_options(&kind("claude"))).await.unwrap();
    for unavailable in ["codex", "something-new"] {
        assert_eq!(
            within(connection.launch_options(&kind(unavailable))).await.unwrap_err(),
            Error::OptionsUnavailable
        );
    }

    let tab = new_tab(&connection).await;
    let launch = || AgentLaunch::new(&tab, &kind("claude")).unwrap();
    let opus = model(&options, "Opus 5.5");
    let too_much = launch().with_options(Some(model(&options, "Sonnet 5.5")), opus.efforts.last()).unwrap();
    assert_eq!(within(connection.start_agent(&too_much)).await.unwrap_err(), Error::OptionNotOffered);

    std::fs::remove_dir_all(home.path().join(".claude/cache")).unwrap();
    let gone = launch().with_options(Some(opus), None).unwrap();
    assert_eq!(within(connection.start_agent(&gone)).await.unwrap_err(), Error::OptionsUnavailable);
    assert_eq!(host.herdr.count("agent.start"), 0);
}

async fn the_permission_modes_of_an_agent_are_listed_with_the_default(way: Way) {
    let (host, home) = host_with(claude_home(&json!({"permissions": {"defaultMode": "bypassPermissions"}}))).await;
    std::fs::remove_dir_all(home.path().join(".claude/cache")).unwrap();
    let connection = host.connect_read_only(way).await;

    let claude = within(connection.permission_modes(&kind("claude"))).await.unwrap().unwrap();
    assert_eq!(
        claude.modes,
        [
            PermissionMode::Manual,
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::Auto,
            PermissionMode::BypassPermissions
        ]
    );
    assert_eq!(claude.default, Some(PermissionMode::BypassPermissions));
    for without in ["codex", "something-new"] {
        assert_eq!(within(connection.permission_modes(&kind(without))).await, Ok(None), "{without}");
    }

    management_command("bypass-permissions deny", &host.service);
    let limited = within(connection.permission_modes(&kind("claude"))).await.unwrap().unwrap();
    assert!(!limited.modes.contains(&PermissionMode::BypassPermissions));
    assert_eq!(limited.default, Some(PermissionMode::BypassPermissions), "使用者自己的設定照樣說");
}

async fn an_agent_is_started_with_the_chosen_permission_mode(way: Way) {
    let (host, _home) = host_with_models().await;
    let connection = host.connect(way).await;
    let options = within(connection.launch_options(&kind("claude"))).await.unwrap();
    let plain = AgentLaunch::new(&new_tab(&connection).await, &kind("claude")).unwrap();

    ready_agent(&connection, &plain).await;
    let plan = plain.with_permission_mode(Some(PermissionMode::Plan)).unwrap();
    ready_agent(&connection, &plan).await;
    ready_agent(&connection, &plan).await;
    let both = plan.with_options(Some(model(&options, "Opus 5.5")), None).unwrap();
    ready_agent(&connection, &both).await;

    let started: Vec<_> = sent(&host.herdr, "agent.start").iter().map(|start| start["args"].clone()).collect();
    assert_eq!(
        started,
        [
            json!(null),
            json!(["--permission-mode", "plan"]),
            json!(["--permission-mode", "plan", "--model", "claude-opus-5-5"])
        ],
        "同一次啟動只送一次,換了模式就是另一次"
    );
}

async fn a_permission_mode_the_host_does_not_allow_starts_nothing(way: Way) {
    let (host, _home) = host_with_models().await;
    let connection = host.connect(way).await;
    let tab = new_tab(&connection).await;
    management_command("bypass-permissions deny", &host.service);

    for (agent, mode) in [("claude", PermissionMode::BypassPermissions), ("codex", PermissionMode::Plan)] {
        let launch = AgentLaunch::new(&tab, &kind(agent)).unwrap().with_permission_mode(Some(mode)).unwrap();
        assert_eq!(within(connection.start_agent(&launch)).await.unwrap_err(), Error::OptionNotOffered, "{agent}");
    }
    let watcher = host.connect_read_only(way).await;
    let launch = AgentLaunch::new(&tab, &kind("claude"))
        .unwrap()
        .with_permission_mode(Some(PermissionMode::Plan))
        .unwrap();
    assert_eq!(within(watcher.start_agent(&launch)).await.unwrap_err(), Error::ReadOnly);
    assert_eq!(host.herdr.count("agent.start"), 0);
}

crate::each_way! {
    the_models_and_efforts_of_an_agent_are_listed_with_their_defaults
    an_agent_is_started_with_the_chosen_model_and_effort
    options_that_cannot_be_used_say_why
    the_permission_modes_of_an_agent_are_listed_with_the_default
    an_agent_is_started_with_the_chosen_permission_mode
    a_permission_mode_the_host_does_not_allow_starts_nothing
}

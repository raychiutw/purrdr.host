//! 以 client 查看、啟用與停用 Agent。對面是行程內真的主機服務,實際的安裝與還原換成替身。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_kind::AgentKind as Kind;
use purrdr_host_service::agent_setup::{AgentSetupExecutor, BoxFuture, ItemReport, SetupItem, items_for};
use purrdr_host_service::protocol::AgentActivationItemState;
use purrdr_relay_client::{ActivationItemKind, ActivationItemState, ActivationProblem, AgentActivation, AgentKind, Error};

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};

/// 記下安裝與還原;Claude Code 的 hook 被使用者的設定擋住,Codex 的整合找不到 herdr。
#[derive(Debug, Default)]
struct Setup {
    installed: Mutex<HashSet<Kind>>,
    calls: Mutex<Vec<String>>,
}

impl Setup {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn reports(&self, agent: Kind) -> Vec<ItemReport> {
        let is_installed = self.installed.lock().unwrap().contains(&agent);
        let report = |item: &SetupItem| match item {
            _ if !is_installed => ItemReport::new(*item, AgentActivationItemState::NotInstalled),
            SetupItem::ClaudeHook => ItemReport {
                reason: Some("claude_settings_locked".to_owned()),
                message: Some("hooks are\ndisabled".to_owned()),
                ..ItemReport::new(*item, AgentActivationItemState::Locked)
            },
            SetupItem::AgentIntegration if agent == Kind::Codex => ItemReport::failed(*item, "agent_integration_herdr_not_found", "no herdr".to_owned()),
            SetupItem::AgentIntegration if agent == Kind::Pi => ItemReport {
                minimum_herdr_version: Some("0.7.2".to_owned()),
                ..ItemReport::failed(*item, "agent_integration_herdr_too_old", "unknown command".to_owned())
            },
            _ => ItemReport::new(*item, AgentActivationItemState::Installed),
        };
        items_for(agent).iter().map(report).collect()
    }
}

impl AgentSetupExecutor for Setup {
    fn states(&self, agents: &[Kind]) -> BoxFuture<'_, Vec<(Kind, Vec<ItemReport>)>> {
        let states = agents.iter().map(|agent| (*agent, self.reports(*agent))).collect();
        Box::pin(async move { states })
    }

    fn install(&self, agent: Kind) -> BoxFuture<'_, Vec<ItemReport>> {
        self.calls.lock().unwrap().push(format!("install {}", agent.herdr_name()));
        self.installed.lock().unwrap().insert(agent);
        Box::pin(async move { self.reports(agent) })
    }

    fn restore(&self, agent: Kind) -> BoxFuture<'_, Result<(), String>> {
        self.calls.lock().unwrap().push(format!("restore {}", agent.herdr_name()));
        self.installed.lock().unwrap().remove(&agent);
        Box::pin(async { Ok(()) })
    }
}

async fn host() -> (RelayHost, Arc<Setup>) {
    let setup = Arc::new(Setup::default());
    let executor = setup.clone();
    let configure = move |config| HostServiceConfig {
        agent_setup: Some(executor.clone()),
        ..config
    };
    (RelayHost::start_with(herdr_with(&[]).await, configure).await, setup)
}

fn of<'a>(activations: &'a [AgentActivation], kind: &str) -> &'a AgentActivation {
    activations.iter().find(|activation| activation.kind.as_str() == kind).unwrap()
}

fn states(activation: &AgentActivation) -> Vec<(ActivationItemKind, ActivationItemState)> {
    activation.items.iter().map(|item| (item.kind, item.state)).collect()
}

async fn a_herdr_too_old_for_an_agent_says_which_version_is_needed(way: Way) {
    let (host, _) = host().await;
    let connection = host.connect(way).await;
    let needs = |activations: &[AgentActivation], kind: &str| of(activations, kind).items[0].needs_herdr.map(|version| version.to_string());

    let on = within(connection.enable_agent(&AgentKind::from("pi".to_owned()))).await.unwrap();
    assert_eq!(of(&on, "pi").items[0].state, ActivationItemState::Failed(ActivationProblem::HerdrTooOld));
    assert_eq!(needs(&on, "pi").as_deref(), Some("0.7.2"));

    let on = within(connection.enable_agent(&AgentKind::from("codex".to_owned()))).await.unwrap();
    assert_eq!(needs(&on, "codex"), None, "不是太舊就不說");
}

async fn each_agent_is_turned_on_and_off_and_what_needs_attention_is_told(way: Way) {
    let (host, setup) = host().await;
    let connection = host.connect(way).await;
    let claude = AgentKind::from("claude".to_owned());
    let codex = AgentKind::from("codex".to_owned());

    let before = within(connection.agent_activations()).await.unwrap();
    let kinds: Vec<&str> = before.iter().map(|activation| activation.kind.as_str()).collect();
    assert_eq!(kinds, ["claude", "codex", "grok", "agy", "pi", "omp"]);
    assert_eq!((of(&before, "claude").name.as_str(), of(&before, "claude").is_enabled), ("Claude Code", false));
    assert_eq!(
        states(of(&before, "agy")),
        [
            (ActivationItemKind::Herdr, ActivationItemState::NotInstalled),
            (ActivationItemKind::AntigravityApprovals, ActivationItemState::NotInstalled),
            (ActivationItemKind::AntigravityUsage, ActivationItemState::NotInstalled),
        ]
    );

    let on = within(connection.enable_agent(&claude)).await.unwrap();
    let turned_on = of(&on, "claude");
    assert_eq!((turned_on.is_enabled, turned_on.other_devices, turned_on.needs_restart), (true, 0, true));
    assert_eq!(
        states(turned_on),
        [
            (ActivationItemKind::Herdr, ActivationItemState::Installed),
            (ActivationItemKind::ClaudeHook, ActivationItemState::Blocked(ActivationProblem::ClaudeSettings)),
        ]
    );
    assert_eq!(turned_on.items[1].detail.as_deref(), Some("hooks aredisabled"), "一行");
    assert!(!of(&on, "codex").is_enabled);

    let on = within(connection.enable_agent(&codex)).await.unwrap();
    assert_eq!(
        states(of(&on, "codex")),
        [
            (ActivationItemKind::Herdr, ActivationItemState::Failed(ActivationProblem::HerdrNotFound)),
            (ActivationItemKind::CodexTitle, ActivationItemState::Installed),
        ]
    );

    let another = host.connect(way).await;
    let seen = within(another.agent_activations()).await.unwrap();
    assert!(!of(&seen, "claude").needs_restart);
    within(another.enable_agent(&codex)).await.unwrap();
    let off = within(connection.disable_agent(&codex)).await.unwrap();
    assert_eq!((of(&off, "codex").is_enabled, of(&off, "codex").other_devices), (false, 1), "別的裝置還啟用著");

    let off = within(connection.disable_agent(&claude)).await.unwrap();
    assert!(!of(&off, "claude").is_enabled);
    assert_eq!(setup.calls(), ["install claude", "install codex", "install codex", "restore claude"]);

    let unheard = AgentKind::from("unheard-of".to_owned());
    assert_eq!(within(connection.enable_agent(&unheard)).await, Err(Error::HostTooOld));
}

async fn a_read_only_device_sees_the_activations_but_does_not_change_them(way: Way) {
    let (host, setup) = host().await;
    let connection = host.connect_read_only(way).await;
    assert_eq!(within(connection.agent_activations()).await.unwrap().len(), 6);
    let claude = AgentKind::from("claude".to_owned());
    assert_eq!(within(connection.enable_agent(&claude)).await, Err(Error::ReadOnly));
    assert_eq!(within(connection.disable_agent(&claude)).await, Err(Error::ReadOnly));
    assert_eq!(setup.calls(), Vec::<String>::new());
}

crate::each_way! {
    a_herdr_too_old_for_an_agent_says_which_version_is_needed
    each_agent_is_turned_on_and_off_and_what_needs_attention_is_told
    a_read_only_device_sees_the_activations_but_does_not_change_them
}

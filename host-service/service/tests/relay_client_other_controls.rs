//! 以 client 讀取與切換 herdr 以外來源的聊天的設定。對面是行程內真的主機服務,herdr 是假的,來源是虛構的工具。

use std::sync::Arc;

use purrdr_host_service::agent_source::{ActFailure, SourceSession, SwitchEnd, Unavailable};
use purrdr_host_service::protocol::{AgentCapability, AgentControlValue, AgentControlsState, AgentModelOption, AgentSession, AgentStatus, AgentSwitchControl};
use purrdr_relay_client::{Ability, AgentControls, Capability, Connection, Error, OtherChat, PermissionMode, Setting, Switch, SwitchOutcome};

use crate::relay_client_other_sources::{host_with, updated};
use crate::support::memory_source::{MemorySource, session};
use crate::support::relay_host::{RelayHost, Way, within};

const TOOLS: [(&str, &str); 2] = [("seedling", "Seedling 2"), ("later-tool", "Later")];

fn value(state: &str, value: Option<&str>, display: Option<&str>) -> AgentControlValue {
    AgentControlValue {
        state: state.to_owned(),
        value: value.map(str::to_owned),
        display: display.map(str::to_owned),
        source: None,
    }
}

/// 模型與推理強度可以選,沒有權限模式。
fn managed() -> AgentControlsState {
    let model = |value: &str, display: &str| AgentModelOption {
        value: value.to_owned(),
        display: display.to_owned(),
    };
    AgentControlsState {
        agent: Some("claude".to_owned()),
        agent_version: None,
        model: value("known", Some("m-large"), Some("Large")),
        effort: value("known", Some("medium"), None),
        permission_mode: value("unsupported", None, None),
        approval_policy: None,
        permission_mode_options: Vec::new(),
        effort_options: ["medium", "high"].map(str::to_owned).to_vec(),
        effort_options_source: Some("catalog".to_owned()),
        model_options: Some(vec![model("m-large", "Large"), model("m-small", "Small")]),
        ultracode: Some(value("unsupported", None, None)),
    }
}

fn chat(session_id: &str, capabilities: &[AgentCapability]) -> SourceSession {
    SourceSession {
        session: Some(AgentSession {
            source: "made-up".to_owned(),
            agent: "claude".to_owned(),
            kind: "id".to_owned(),
            value: session_id.to_owned(),
        }),
        capabilities: capabilities.to_vec(),
        ..session("chat-1")
    }
}

struct Fixture {
    tool: Arc<MemorySource>,
    host: RelayHost,
    connection: Connection,
    chat: OtherChat,
}

async fn listed(connection: &Connection, expected: impl Fn(&OtherChat) -> bool) -> OtherChat {
    let mut updates = connection.watch_other_chats();
    let listed = updated(&mut updates, |listed| listed.chats.first().is_some_and(&expected)).await;
    listed.chats.into_iter().next().unwrap()
}

impl Fixture {
    async fn start(way: Way, (id, name): (&'static str, &'static str)) -> Self {
        let tool = MemorySource::new(id, name, vec![chat("s-1", &[AgentCapability::Read])]);
        tool.manage_controls(managed());
        let host = host_with(&[&tool]).await;
        let connection = host.connect_including_other_sources(way).await;
        let chat = listed(&connection, |_| true).await;
        Fixture { tool, host, connection, chat }
    }

    async fn controls(&self) -> Result<AgentControls, Error> {
        within(self.connection.other_controls(&self.chat)).await
    }

    async fn switch(&self, to: Switch) -> Result<(SwitchOutcome, AgentControls), Error> {
        let report = within(self.connection.switch_other(&self.chat, &to)).await?;
        Ok((report.outcome, report.controls))
    }
}

fn effort(level: &str) -> Switch {
    Switch::Effort(level.to_owned())
}

async fn the_settings_and_what_can_be_chosen_are_what_the_host_says(way: Way) {
    for tool in TOOLS {
        let fixture = Fixture::start(way, tool).await;
        assert!(fixture.connection.supports(Capability::OtherControls));

        let controls = fixture.controls().await.unwrap();

        let Setting::Known(model) = &controls.model else { panic!("{controls:?}") };
        assert_eq!((model.id.as_str(), model.name.as_str()), ("m-large", "Large"));
        let models = controls.models.as_ref().unwrap().iter();
        let models: Vec<_> = models.map(|model| (model.id.as_str(), model.name.as_str())).collect();
        assert_eq!(models, [("m-large", "Large"), ("m-small", "Small")]);
        assert_eq!(controls.effort, Setting::Known("medium".to_owned()));
        assert_eq!(
            (controls.efforts.as_slice(), controls.efforts_are_guessed),
            (["medium", "high"].map(str::to_owned).as_slice(), false)
        );
        assert_eq!(
            (&controls.permission_mode, controls.permission_modes.as_slice()),
            (&Setting::Unsupported, [].as_slice())
        );
        assert_eq!(controls.ultracode, Setting::Unsupported);
    }
}

async fn a_switch_says_whether_it_is_in_use_or_waits_for_the_next_turn(way: Way) {
    for tool in TOOLS {
        let fixture = Fixture::start(way, tool).await;

        let (outcome, controls) = fixture.switch(effort("high")).await.unwrap();
        assert_eq!((outcome, controls.effort), (SwitchOutcome::Switched, Setting::Known("high".to_owned())));

        fixture.tool.switch_with(Ok(SwitchEnd::NextTurn));
        let (outcome, controls) = fixture.switch(effort("medium")).await.unwrap();
        assert_eq!(
            (outcome, controls.effort),
            (SwitchOutcome::NextTurn, Setting::Known("high".to_owned())),
            "這一輪還在用原本的"
        );
        let picked = |level: &str| (AgentSwitchControl::Effort, level.to_owned());
        assert_eq!(fixture.tool.switched(), [picked("high"), picked("medium")]);
    }
}

async fn a_switch_that_did_not_happen_says_why_and_what_is_set(way: Way) {
    let fixture = Fixture::start(way, TOOLS[0]).await;
    for (to, expected) in [
        (Switch::PermissionMode(PermissionMode::Plan), SwitchOutcome::Unsupported),
        (Switch::Ultracode(true), SwitchOutcome::Unsupported),
        (Switch::Model("m-other".to_owned()), SwitchOutcome::NotOffered),
        (effort("max"), SwitchOutcome::NotOffered),
    ] {
        let (outcome, controls) = fixture.switch(to.clone()).await.unwrap();
        assert_eq!((outcome, controls.effort), (expected, Setting::Known("medium".to_owned())), "{to:?}");
    }

    fixture.tool.switch_with(Err(ActFailure::Refused("busy".to_owned())));
    let (outcome, controls) = fixture.switch(effort("high")).await.unwrap();
    assert_eq!((outcome, controls.effort), (SwitchOutcome::Refused, Setting::Known("medium".to_owned())));
    assert_eq!(fixture.tool.switched(), []);

    fixture.tool.switch_with(Ok(SwitchEnd::Unproven));
    assert_eq!(fixture.switch(effort("high")).await, Err(Error::OutcomeUnknown));
    assert_eq!(fixture.tool.switched().len(), 1, "不會自己再送");

    fixture.tool.switch_with(Ok(SwitchEnd::InEffect));
    fixture.tool.change(SourceSession {
        status: AgentStatus::Blocked,
        ..chat("s-1", &[AgentCapability::Read])
    });
    listed(&fixture.connection, |now| now.status != fixture.chat.status).await;
    assert_eq!(fixture.switch(effort("medium")).await.unwrap().0, SwitchOutcome::NeedsAnswer);
    assert_eq!(fixture.tool.switched().len(), 1);
}

async fn a_chat_that_cannot_be_read_or_changed_is_an_error(way: Way) {
    let mut fixture = Fixture::start(way, TOOLS[0]).await;
    let read_only = fixture.host.connect_read_only(way).await;
    assert_eq!(within(read_only.switch_other(&fixture.chat, &effort("high"))).await, Err(Error::ReadOnly));
    let plain = fixture.host.connect(way).await;
    assert_eq!(within(plain.other_controls(&fixture.chat)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.switch_other(&fixture.chat, &effort("high"))).await, Err(Error::HostTooOld));

    fixture.tool.change(chat("s-2", &[AgentCapability::Read]));
    listed(&fixture.connection, |now| *now != fixture.chat).await;
    assert_eq!(fixture.switch(effort("high")).await, Err(Error::ChatChanged));

    fixture.tool.unavailable(Unavailable::NotRunning);
    let now = listed(&fixture.connection, |now| now.abilities.is_empty()).await;
    for chat in [fixture.chat.clone(), now] {
        fixture.chat = chat;
        assert_eq!(fixture.controls().await, Err(Error::SourceUnavailable));
        assert_eq!(fixture.switch(effort("high")).await, Err(Error::SourceUnavailable));
        assert_eq!(within(read_only.switch_other(&fixture.chat, &effort("high"))).await, Err(Error::ReadOnly));
        assert_eq!(within(plain.other_controls(&fixture.chat)).await, Err(Error::HostTooOld));
        assert_eq!(within(plain.switch_other(&fixture.chat, &effort("high"))).await, Err(Error::HostTooOld));
    }
    assert_eq!(fixture.tool.switched(), []);
}

async fn an_agent_in_a_terminal_is_read_from_its_screen(way: Way) {
    let rule = "─".repeat(60);
    let tool = MemorySource::new("seedling", "Seedling 2", vec![chat("s-1", &[AgentCapability::Terminal])]);
    tool.terminal
        .print(&format!("{rule}\r\n❯ \r\n{rule}\r\n  ⏵⏵ accept edits on (shift+tab to cycle)\r\n"));
    let host = host_with(&[&tool]).await;
    let connection = host.connect_including_other_sources(way).await;
    let chat = listed(&connection, |chat| chat.can(Ability::Terminal)).await;

    let controls = within(connection.other_controls(&chat)).await.unwrap();

    assert_eq!(controls.kind.as_ref().unwrap().as_str(), "claude");
    assert_eq!(controls.permission_mode, Setting::Known(PermissionMode::AcceptEdits));
    assert!(controls.permission_modes.contains(&PermissionMode::Plan));
}

crate::each_way! {
    the_settings_and_what_can_be_chosen_are_what_the_host_says
    a_switch_says_whether_it_is_in_use_or_waits_for_the_next_turn
    a_switch_that_did_not_happen_says_why_and_what_is_set
    a_chat_that_cannot_be_read_or_changed_is_an_error
    an_agent_in_a_terminal_is_read_from_its_screen
}

//! 以 client 開新聊天:列出 Workspace 與 Agent、建立 Tab、啟動 Agent 並送出第一則訊息。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
#[cfg(unix)]
use purrdr_host_service::herdr_cli::HerdrCli;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{
    AgentKind, AgentLaunch, ChatStatus, Connection, Delivery, Discarded, Error, Launched, NewTab, OutgoingMessage, ReadyAgent, Tab, Workspace, WorkspaceId,
};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

pub(crate) const FOLDER: &str = "/Users/demo/Projects/ledger";

/// (Tab, Pane, Agent 狀態);沒有狀態的是終端機。
pub(crate) type Place<'a> = (&'a str, &'a str, Option<&'a str>);

/// 每個 Workspace 是編號與它的 Pane。
pub(crate) fn snapshot(workspaces: &[(&str, &[Place])]) -> Value {
    let (mut tabs, mut panes, mut agents): (Vec<Value>, Vec<Value>, Vec<Value>) = Default::default();
    for (workspace, places) in workspaces {
        for (tab, pane, status) in *places {
            if !tabs.iter().any(|known| known["tab_id"] == *tab) {
                tabs.push(json!({"tab_id": tab, "workspace_id": workspace, "label": format!("{tab} name")}));
            }
            let mut entry = json!({"pane_id": pane, "workspace_id": workspace, "tab_id": tab, "cwd": FOLDER, "agent_status": status.unwrap_or("unknown")});
            if status.is_some() {
                entry["agent"] = json!("claude");
                agents.push(entry.clone());
            }
            panes.push(entry);
        }
    }
    let workspaces: Vec<Value> = workspaces
        .iter()
        .map(|(id, _)| json!({"workspace_id": id, "label": format!("{id} name")}))
        .collect();
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": workspaces, "tabs": tabs, "panes": panes, "agents": agents, "layouts": []
    }}})
}

pub(crate) async fn herdr_with(snapshot: Value) -> FakeHerdr {
    FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("session.snapshot", snapshot)]).await
}

type Panes<'a> = Vec<(&'a str, Option<ChatStatus>)>;
type Tabs<'a> = Vec<(&'a str, &'a str, Panes<'a>)>;

fn panes(tab: &Tab) -> Panes<'_> {
    tab.panes
        .iter()
        .map(|pane| (pane.id.as_str(), pane.agent.as_ref().map(|agent| agent.status)))
        .collect()
}

fn listed(workspaces: &[Workspace]) -> Vec<(&str, &str, Tabs<'_>)> {
    workspaces
        .iter()
        .map(|workspace| {
            let tabs = workspace.tabs.iter().map(|tab| (tab.id.as_str(), tab.name.as_str(), panes(tab))).collect();
            (workspace.id.as_str(), workspace.name.as_str(), tabs)
        })
        .collect()
}

async fn workspaces_are_listed_with_their_tabs_and_panes(way: Way) {
    let places: &[_] = &[
        ("w1:t1", "w1:p1", Some("working")),
        ("w1:t1", "w1:p2", None),
        ("w1:t2", "w1:p3", Some("blocked")),
    ];
    let host = RelayHost::start(herdr_with(snapshot(&[("w1", places), ("w2", &[("w2:t1", "w2:p1", None)])])).await).await;
    let connection = host.connect_read_only(way).await;

    let workspaces = within(connection.workspaces()).await.unwrap();

    assert_eq!(
        listed(&workspaces),
        [
            (
                "w1",
                "w1 name",
                vec![
                    ("w1:t1", "w1:t1 name", vec![("w1:p1", Some(ChatStatus::Working)), ("w1:p2", None)]),
                    ("w1:t2", "w1:t2 name", vec![("w1:p3", Some(ChatStatus::NeedsYou))]),
                ]
            ),
            ("w2", "w2 name", vec![("w2:t1", "w2:t1 name", vec![("w2:p1", None)])]),
        ]
    );
    let pane = &workspaces[0].tabs[0].panes[0];
    assert_eq!(pane.folder.as_deref(), Some(FOLDER));
    assert_eq!(pane.agent.as_ref().unwrap().name.as_deref(), Some("Claude Code"));
    let chats = within(connection.chats()).await.unwrap();
    assert_eq!(
        (&chats[0].id.pane(), &chats[0].tab),
        (&pane.id, &workspaces[0].tabs[0].id),
        "和聊天列表對得起來"
    );
}

async fn the_agents_installed_on_the_host_are_listed(way: Way) {
    let home = tempfile::tempdir().unwrap();
    for folder in [".claude", ".gemini/antigravity-cli"] {
        std::fs::create_dir_all(home.path().join(folder)).unwrap();
    }
    let transcripts = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let configure = move |config| HostServiceConfig {
        transcripts: transcripts.clone(),
        ..config
    };
    let host = RelayHost::start_with(herdr_with(snapshot(&[])).await, configure).await;
    let connection = host.connect_read_only(way).await;

    let agents = within(connection.agents()).await.unwrap();

    let listed: Vec<_> = agents.iter().map(|agent| (agent.kind.as_str(), agent.name.as_str())).collect();
    assert_eq!(listed, [("claude", "Claude Code"), ("agy", "Antigravity")]);
}

pub(crate) fn refusal(code: &str) -> Value {
    json!({"id": "", "error": {"code": code, "message": "refused"}})
}

pub(crate) fn created_workspace() -> Value {
    json!({"id": "", "result": {"type": "workspace_created", "workspace": {"workspace_id": "w5"}, "tab": {"tab_id": "w5:t1"}, "root_pane": {"pane_id": "w5:p1"}}})
}

pub(crate) fn created_tab() -> Value {
    json!({"id": "", "result": {"type": "tab_created", "tab": {"tab_id": "w1:t9"}, "root_pane": {"pane_id": "w1:p9"}}})
}

/// 已經有一個 Workspace `w1`,可以建立 Workspace 與 Tab。
pub(crate) async fn herdr_for_new_chats() -> FakeHerdr {
    let herdr = herdr_with(snapshot(&[("w1", &[("w1:t1", "w1:p1", Some("idle"))])])).await;
    herdr.set_reply("workspace.create", created_workspace());
    herdr.set_reply("tab.create", created_tab());
    herdr
}

pub(crate) fn sent(herdr: &FakeHerdr, method: &str) -> Vec<Value> {
    let requests = herdr.requests().into_iter().filter(|request| request["method"] == method);
    requests.map(|request| request["params"].clone()).collect()
}

pub(crate) fn existing() -> WorkspaceId {
    WorkspaceId::from("w1".to_owned())
}

async fn a_tab_is_created_in_a_new_or_an_existing_workspace(way: Way) {
    let host = RelayHost::start(herdr_for_new_chats().await).await;
    let connection = host.connect(way).await;
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().to_str().unwrap();

    let in_new = within(connection.create_workspace(folder, Some("帳本"))).await.unwrap();
    let in_existing = within(connection.create_tab(&existing(), Some("修測試"))).await.unwrap();

    assert_eq!((in_new.workspace().as_str(), in_new.pane().as_str()), ("w5", "w5:p1"));
    assert_eq!((in_existing.workspace().as_str(), in_existing.pane().as_str()), ("w1", "w1:p9"));
    assert_eq!(sent(&host.herdr, "workspace.create"), [json!({"cwd": folder, "label": "帳本", "focus": false})]);
    assert_eq!(
        sent(&host.herdr, "tab.create"),
        [json!({"workspace_id": "w1", "label": "修測試", "focus": false})]
    );
}

async fn a_tab_that_was_not_created_says_why(way: Way) {
    let host = RelayHost::start(herdr_for_new_chats().await).await;
    let connection = host.connect(way).await;

    for (folder, name, reason) in [
        ("relative/folder", None, Error::InvalidFolder),
        (
            "/no/such/folder/for/purrdr",
            None,
            if cfg!(windows) { Error::InvalidFolder } else { Error::FolderNotFound },
        ),
        ("/", Some("  "), Error::InvalidName),
        ("/", Some("a\nb"), Error::InvalidName),
    ] {
        assert_eq!(
            within(connection.create_workspace(folder, name)).await.unwrap_err(),
            reason,
            "{folder} {name:?}"
        );
    }
    assert_eq!(within(connection.create_tab(&existing(), Some(""))).await.unwrap_err(), Error::InvalidName);
    assert_eq!(sent(&host.herdr, "tab.create").len() + sent(&host.herdr, "workspace.create").len(), 0);

    let unsupported = json!({"id": "", "error": {"code": "invalid_request", "message": "invalid request: unknown variant `tab.create`, expected one of"}});
    for (reply, reason) in [
        (recorded("error.tab-create-workspace-not-found.ndjson"), Error::WorkspaceGone),
        (unsupported, Error::HerdrTooOld { needs: Some((0, 7, 2).into()) }),
        (refusal("something_new"), Error::HerdrRefused),
    ] {
        host.herdr.reply_once("tab.create", reply);
        assert_eq!(within(connection.create_tab(&existing(), None)).await.unwrap_err(), reason);
    }

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.create_tab(&existing(), None)).await.unwrap_err(), Error::ReadOnly);
    assert_eq!(within(watcher.create_workspace("/", None)).await.unwrap_err(), Error::ReadOnly);
    assert_eq!(sent(&host.herdr, "tab.create").len(), 3);
}

async fn a_creation_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_for_new_chats().await).await;
    let connection = Arc::new(host.connect(way).await);
    for reply in [json!({"id": "", "result": {"type": "tab_created"}}), json!({"id": ""})] {
        host.herdr.reply_once("tab.create", reply);
        assert_eq!(
            within(connection.create_tab(&existing(), None)).await.unwrap_err(),
            Error::OutcomeUnknown,
            "沒有編號不猜"
        );
    }

    let _gate = host.herdr.hold_next("tab.create");
    let creating = tokio::spawn({
        let connection = connection.clone();
        async move { connection.create_tab(&existing(), None).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("tab.create") == 3).await;
    let host = host.restart().await;

    assert_eq!(within(creating).await.unwrap().unwrap_err(), Error::OutcomeUnknown);
    assert_eq!(within(connection.workspaces()).await.unwrap().len(), 1, "可以重新讀取列表");
    assert_eq!(host.herdr.count("tab.create"), 3);
}

#[cfg(unix)]
async fn only_a_change_herdr_received_before_it_stopped_has_an_unknown_outcome(way: Way) {
    let herdr = herdr_with(snapshot(&[("w1", &[("w1:t1", "w1:p1", None)])])).await;
    let host = RelayHost::start_with(herdr, |config| HostServiceConfig {
        herdr_cli: HerdrCli::at_path("/usr/bin/true".into(), Vec::new()),
        ..config
    })
    .await;
    let connection = Arc::new(host.connect(way).await);
    let gate = host.herdr.hold_next("tab.create");
    let creating = tokio::spawn({
        let connection = connection.clone();
        async move { connection.create_tab(&existing(), None).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("tab.create") == 1).await;
    std::fs::remove_file(host.herdr.socket.native_name()).unwrap();
    gate.release();

    assert_eq!(within(creating).await.unwrap().unwrap_err(), Error::OutcomeUnknown, "herdr 收到了才停");
    assert_eq!(within(connection.workspaces()).await.unwrap_err(), Error::HerdrStopped);

    assert_eq!(
        within(connection.create_tab(&existing(), None)).await.unwrap_err(),
        Error::HerdrStopped,
        "這一次確定沒有送到"
    );
    assert_eq!(host.herdr.count("tab.create"), 1);
}

#[cfg(unix)]
async fn a_host_without_herdr_says_so_instead_of_showing_an_empty_list(way: Way) {
    let herdr = herdr_with(snapshot(&[("w1", &[("w1:t1", "w1:p1", None)])])).await;
    let host = RelayHost::start_with(herdr, |config| HostServiceConfig {
        herdr_cli: HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new()),
        ..config
    })
    .await;
    let connection = host.connect(way).await;
    std::fs::remove_file(host.herdr.socket.native_name()).unwrap();

    assert_eq!(within(connection.workspaces()).await.unwrap_err(), Error::HerdrMissing);
    assert_eq!(within(connection.chats()).await.unwrap_err(), Error::HerdrMissing);
    assert_eq!(within(connection.create_tab(&existing(), None)).await.unwrap_err(), Error::HerdrMissing);
}

pub(crate) async fn new_tab(connection: &Connection) -> NewTab {
    within(connection.create_tab(&existing(), None)).await.unwrap()
}

fn claude() -> AgentKind {
    AgentKind::from("claude".to_owned())
}

/// 也可以啟動 Agent,馬上就緒並收得到訊息。
pub(crate) async fn herdr_for_launching() -> FakeHerdr {
    let herdr = herdr_for_new_chats().await;
    herdr.set_reply("agent.start", recorded("agent.start.ndjson"));
    herdr.set_reply("agent.get", recorded("agent.get.ready.ndjson"));
    let mut prompted = recorded("agent.prompt.ndjson");
    prompted["result"]["delivery"] = json!("written_to_pty");
    herdr.set_reply("agent.prompt", prompted);
    herdr.set_reply("agent.wait", recorded("agent.wait.matched.ndjson"));
    herdr
}

pub(crate) async fn ready_agent(connection: &Connection, launch: &AgentLaunch) -> ReadyAgent {
    match within(connection.start_agent(launch)).await.unwrap() {
        Launched::Ready(agent) => agent,
        Launched::NotReady => panic!("應該就緒"),
    }
}

async fn a_started_agent_gets_the_first_message(way: Way) {
    let host = RelayHost::start(herdr_for_launching().await).await;
    let connection = host.connect(way).await;
    let tab = new_tab(&connection).await;

    let agent = ready_agent(&connection, &AgentLaunch::new(&tab, &claude()).unwrap()).await;
    let message = OutgoingMessage::first(&agent, "整理一下").unwrap();
    assert_eq!(within(connection.send(&message)).await, Ok(Delivery::Confirmed));
    assert_eq!(within(connection.send(&message)).await, Ok(Delivery::Confirmed), "同一則再送也不會重做");

    assert_eq!(
        sent(&host.herdr, "agent.start"),
        [json!({"name": "claude-w1-p9", "kind": "claude", "pane_id": "w1:p9", "timeout_ms": 60000})]
    );
    let prompts = sent(&host.herdr, "agent.prompt");
    assert_eq!(prompts.len(), 1);
    assert_eq!((&prompts[0]["target"], &prompts[0]["text"]), (&json!("w1:p9"), &json!("整理一下")));
}

async fn an_agent_that_waits_for_the_user_is_started_but_not_ready(way: Way) {
    let host = RelayHost::start(herdr_for_launching().await).await;
    let connection = host.connect(way).await;
    host.herdr.set_reply("agent.get", recorded("agent.get.blocked-launch-pending.ndjson"));
    let launch = AgentLaunch::new(&new_tab(&connection).await, &claude()).unwrap();
    assert!(matches!(within(connection.start_agent(&launch)).await, Ok(Launched::NotReady)));

    host.herdr.reply_once("agent.start", refusal("agent_not_ready"));
    let launch = AgentLaunch::new(&new_tab(&connection).await, &claude()).unwrap();
    assert!(matches!(within(connection.start_agent(&launch)).await, Ok(Launched::NotReady)));
}

async fn an_agent_whose_start_is_interrupted_by_a_drop_is_started_once(way: Way) {
    let host = RelayHost::start(herdr_for_launching().await).await;
    let connection = Arc::new(host.connect(way).await);
    let launch = Arc::new(AgentLaunch::new(&new_tab(&connection).await, &claude()).unwrap());
    let gate = host.herdr.hold_next("agent.start");
    let starting = tokio::spawn({
        let (connection, launch) = (connection.clone(), launch.clone());
        async move { connection.start_agent(&launch).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("agent.start") == 1).await;

    host.drop_client().await;
    gate.release();

    assert!(matches!(within(starting).await.unwrap(), Ok(Launched::Ready(_))));
    ready_agent(&connection, &launch).await;
    assert_eq!(host.herdr.count("agent.start"), 1);
}

async fn an_agent_being_started_when_the_host_restarted_has_an_unknown_outcome(way: Way) {
    let host = RelayHost::start(herdr_for_launching().await).await;
    let connection = Arc::new(host.connect(way).await);
    let launch = Arc::new(AgentLaunch::new(&new_tab(&connection).await, &claude()).unwrap());
    let _gate = host.herdr.hold_next("agent.start");
    let starting = tokio::spawn({
        let (connection, launch) = (connection.clone(), launch.clone());
        async move { connection.start_agent(&launch).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("agent.start") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(starting).await.unwrap().unwrap_err(), Error::OutcomeUnknown);
    assert_eq!(within(connection.start_agent(&launch)).await.unwrap_err(), Error::OutcomeUnknown);
    assert_eq!(host.herdr.count("agent.start"), 1);
}

async fn an_agent_waits_for_the_shell_and_a_refused_start_says_why(way: Way) {
    let host = RelayHost::start(herdr_for_launching().await).await;
    let connection = host.connect(way).await;
    let tab = new_tab(&connection).await;
    let start = async || within(connection.start_agent(&AgentLaunch::new(&tab, &claude()).unwrap())).await;

    host.herdr.reply_once("agent.start", recorded("error.agent-start-pane-busy.ndjson"));
    assert!(matches!(start().await, Ok(Launched::Ready(_))), "shell 剛開還沒準備好時再試");
    assert_eq!(host.herdr.count("agent.start"), 2);

    for (reply, reason) in [
        ("error.agent-start-unknown-kind.ndjson", Error::AgentUnsupported),
        ("error.agent-start-pane-not-found.ndjson", Error::PaneGone),
        ("error.agent-start-pane-busy.ndjson", Error::PaneBusy),
        ("error.agent-start-name-taken.ndjson", Error::AgentNameTaken),
    ] {
        host.herdr.set_reply("agent.start", recorded(reply));
        assert_eq!(start().await.unwrap_err(), reason, "{reply}");
    }

    let starts = host.herdr.count("agent.start");
    let watcher = host.connect_read_only(way).await;
    let launch = AgentLaunch::new(&tab, &claude()).unwrap();
    assert_eq!(within(watcher.start_agent(&launch)).await.unwrap_err(), Error::ReadOnly);
    assert_eq!(host.herdr.count("agent.start"), starts);
}

async fn a_first_message_the_agent_is_not_ready_for_says_so(way: Way) {
    let host = RelayHost::start(herdr_for_launching().await).await;
    let connection = host.connect(way).await;
    let agent = ready_agent(&connection, &AgentLaunch::new(&new_tab(&connection).await, &claude()).unwrap()).await;
    host.herdr.set_reply("agent.prompt", refusal("agent_not_ready"));

    let sent = within(connection.send(&OutgoingMessage::first(&agent, "太早").unwrap())).await;

    assert_eq!(sent, Err(Error::AgentNotReady));

    host.herdr.set_reply("agent.prompt", refusal("pane_not_found"));
    let gone = within(connection.send(&OutgoingMessage::first(&agent, "已經關了").unwrap())).await;
    assert_eq!(gone, Err(Error::PaneGone));

    host.herdr.set_reply("agent.prompt", json!({"id": ""}));
    let unanswered = within(connection.send(&OutgoingMessage::first(&agent, "沒有回答").unwrap())).await;
    assert_eq!(unanswered, Err(Error::OutcomeUnknown));
}

/// 開到一半的 Tab `w1:t9` 與 Workspace `w5` 都在主機上,`agent` 是 Tab 裡 Agent 的狀態。
fn half_created(agent: Option<&str>) -> Value {
    snapshot(&[
        ("w1", &[("w1:t1", "w1:p1", Some("idle")), ("w1:t9", "w1:p9", agent)]),
        ("w5", &[("w5:t1", "w5:p1", None)]),
    ])
}

async fn herdr_for_discarding() -> FakeHerdr {
    let herdr = herdr_for_launching().await;
    herdr.set_reply("session.snapshot", half_created(None));
    herdr.set_reply("tab.close", recorded("tab.close.ndjson"));
    herdr.set_reply("workspace.close", recorded("workspace.close.ndjson"));
    herdr
}

fn closes(herdr: &FakeHerdr) -> usize {
    herdr.count("tab.close") + herdr.count("workspace.close")
}

async fn what_was_created_is_closed_when_no_agent_was_started(way: Way) {
    let host = RelayHost::start(herdr_for_discarding().await).await;
    let connection = host.connect(way).await;
    let folder = tempfile::tempdir().unwrap();
    let workspace = within(connection.create_workspace(folder.path().to_str().unwrap(), None)).await.unwrap();
    let tab = new_tab(&connection).await;
    host.herdr.set_reply("agent.start", recorded("error.agent-start-unknown-kind.ndjson"));
    let launch = AgentLaunch::new(&tab, &claude()).unwrap();
    assert_eq!(within(connection.start_agent(&launch)).await.unwrap_err(), Error::AgentUnsupported);

    assert_eq!(within(connection.discard(&workspace)).await, Ok(Discarded::Closed));
    assert_eq!(within(connection.discard(&tab)).await, Ok(Discarded::Closed));
    assert_eq!(sent(&host.herdr, "workspace.close"), [json!({"workspace_id": "w5"})]);
    assert_eq!(sent(&host.herdr, "tab.close"), [json!({"tab_id": "w1:t9"})]);

    assert_eq!(within(connection.discard(&tab)).await, Ok(Discarded::AlreadyGone), "編號可能已經給了別的 Tab");
    assert_eq!(within(connection.start_agent(&launch)).await.unwrap_err(), Error::PaneGone);
    assert_eq!((closes(&host.herdr), host.herdr.count("agent.start")), (2, 1));
}

async fn a_tab_whose_agent_was_or_may_have_been_started_is_kept(way: Way) {
    let host = RelayHost::start(herdr_for_discarding().await).await;
    let connection = host.connect(way).await;
    let started = new_tab(&connection).await;
    ready_agent(&connection, &AgentLaunch::new(&started, &claude()).unwrap()).await;
    assert_eq!(within(connection.discard(&started)).await, Ok(Discarded::Kept));

    let unknown = new_tab(&connection).await;
    host.herdr.reply_once("agent.start", json!({"id": ""}));
    let launch = AgentLaunch::new(&unknown, &claude()).unwrap();
    assert_eq!(within(connection.start_agent(&launch)).await.unwrap_err(), Error::OutcomeUnknown);
    assert_eq!(within(connection.discard(&unknown.clone())).await, Ok(Discarded::Kept));
    assert_eq!(closes(&host.herdr), 0);
}

async fn a_tab_someone_else_uses_or_closed_is_left_alone(way: Way) {
    let host = RelayHost::start(herdr_for_discarding().await).await;
    let connection = host.connect(way).await;
    let folder = tempfile::tempdir().unwrap();
    let workspace = within(connection.create_workspace(folder.path().to_str().unwrap(), None)).await.unwrap();
    let tab = new_tab(&connection).await;

    let alone = ("w1", &[("w1:t9", "w1:p9", None)] as &[_]);
    let split = ("w1", &[("w1:t1", "w1:p1", None), ("w1:t9", "w1:p9", None), ("w1:t9", "w1:p10", None)] as &[_]);
    let reused = ("w1", &[("w1:t1", "w1:p1", None), ("w1:t9", "w1:p11", None)] as &[_]);
    for used in [half_created(Some("idle")), snapshot(&[alone]), snapshot(&[split]), snapshot(&[reused])] {
        host.herdr.set_reply("session.snapshot", used.clone());
        assert_eq!(within(connection.discard(&tab)).await, Ok(Discarded::Kept), "{used}");
    }
    host.herdr
        .set_reply("session.snapshot", snapshot(&[("w5", &[("w5:t1", "w5:p1", None), ("w5:t2", "w5:p2", None)])]));
    assert_eq!(within(connection.discard(&workspace)).await, Ok(Discarded::Kept));
    assert_eq!(within(connection.discard(&tab)).await, Ok(Discarded::AlreadyGone));

    let another = new_tab(&connection).await;
    host.herdr.set_reply("session.snapshot", half_created(None));
    assert_eq!(within(connection.discard(&tab)).await, Ok(Discarded::AlreadyGone), "同一個編號已經是別的 Tab");
    assert_eq!(closes(&host.herdr), 0);

    host.herdr.set_reply("tab.close", recorded("error.tab-close-not-found.ndjson"));
    assert_eq!(within(connection.discard(&another)).await, Ok(Discarded::AlreadyGone));
}

async fn a_discard_that_did_not_happen_says_why(way: Way) {
    let host = RelayHost::start(herdr_for_discarding().await).await;
    let connection = host.connect(way).await;
    let folder = tempfile::tempdir().unwrap();
    let workspace = within(connection.create_workspace(folder.path().to_str().unwrap(), None)).await.unwrap();
    let tab = new_tab(&connection).await;

    host.herdr.set_reply("workspace.close", recorded("error.workspace-close-group-required.ndjson"));
    assert_eq!(within(connection.discard(&workspace)).await, Err(Error::WorktreesOpen));
    host.herdr.reply_once("tab.close", json!({"id": ""}));
    assert_eq!(within(connection.discard(&tab)).await, Err(Error::OutcomeUnknown));
    assert_eq!(host.herdr.count("tab.close"), 1, "不自動重送");

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.discard(&tab)).await, Err(Error::ReadOnly));
    assert_eq!(host.herdr.count("tab.close"), 1);
}

crate::each_way! {
    what_was_created_is_closed_when_no_agent_was_started
    a_tab_whose_agent_was_or_may_have_been_started_is_kept
    a_tab_someone_else_uses_or_closed_is_left_alone
    a_discard_that_did_not_happen_says_why
    a_started_agent_gets_the_first_message
    an_agent_that_waits_for_the_user_is_started_but_not_ready
    an_agent_whose_start_is_interrupted_by_a_drop_is_started_once
    an_agent_being_started_when_the_host_restarted_has_an_unknown_outcome
    an_agent_waits_for_the_shell_and_a_refused_start_says_why
    a_first_message_the_agent_is_not_ready_for_says_so
    a_tab_is_created_in_a_new_or_an_existing_workspace
    a_tab_that_was_not_created_says_why
    a_creation_whose_outcome_is_unknown_is_not_repeated
    the_agents_installed_on_the_host_are_listed
    workspaces_are_listed_with_their_tabs_and_panes
}

#[cfg(unix)]
mod when_herdr_stops {
    use super::{a_host_without_herdr_says_so_instead_of_showing_an_empty_list, only_a_change_herdr_received_before_it_stopped_has_an_unknown_outcome};

    crate::each_way! {
        only_a_change_herdr_received_before_it_stopped_has_an_unknown_outcome
        a_host_without_herdr_says_so_instead_of_showing_an_empty_list
    }
}

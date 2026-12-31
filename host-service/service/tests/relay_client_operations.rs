//! 中繼 client 連上之後的操作:只用 client 的公開介面,對面是行程內真的主機服務加假中繼,herdr 是假的。

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{
    Capability, Chat, ChatStatus, ChatUpdates, Connection, Conversation, ConversationChange, Credentials, Delivery, Error, ForceStopOutcome, LastMessage,
    Message, OutgoingMessage, Part, Role, StopOutcome, StopReport, TabId,
};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};
use tempfile::TempDir;
use tokio::task::JoinHandle;

async fn recorded_herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await
}

async fn a_connection_tells_what_the_host_supports_and_whether_the_device_is_read_only(way: Way) {
    let host = RelayHost::start(recorded_herdr().await).await;

    let full = host.connect(way).await;
    let read_only = host.connect_read_only(way).await;

    assert!(!full.is_read_only());
    assert!(read_only.is_read_only());
    for capability in [
        Capability::Conversations,
        Capability::Stop,
        Capability::Approvals,
        Capability::DenyReason,
        Capability::Questions,
        Capability::ScreenRequests,
        Capability::TerminalReplay,
    ] {
        assert!(full.supports(capability), "{capability:?}");
    }
    within(full.close()).await;
}

/// 每個 (Pane, 狀態) 一個 Tab,名稱就是 Pane。
pub(crate) fn panes(agents: &[(&str, &str)]) -> Value {
    let tabs: Vec<Value> = agents
        .iter()
        .map(|(pane, _)| json!({"tab_id": format!("{pane}-tab"), "workspace_id": "w1", "label": pane}))
        .collect();
    let agents: Vec<Value> = agents
        .iter()
        .map(|(pane, status)| {
            json!({"pane_id": pane, "workspace_id": "w1", "tab_id": format!("{pane}-tab"), "agent": "claude", "agent_status": status,
                   "cwd": "/Users/demo/Projects/ledger",
                   "agent_session": {"source": "herdr:claude", "agent": "claude", "kind": "id", "value": format!("session-{}", pane.replace(':', "-"))}})
        })
        .collect();
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "ledger"}], "tabs": tabs, "agents": agents
    }}})
}

pub(crate) async fn herdr_with(agents: &[(&str, &str)]) -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", panes(agents)),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await
}

/// herdr 之後回報 `agents`,並推出 `pane` 的狀態變化。
fn status_changes(herdr: &FakeHerdr, agents: &[(&str, &str)], pane: &str) {
    herdr.set_reply("session.snapshot", panes(agents));
    let status = agents.iter().find(|(id, _)| *id == pane).unwrap().1;
    herdr.push_event(json!({"event": "pane_agent_status_changed", "data": {"pane_id": pane, "agent_status": status}}));
}

fn statuses(chats: &[Chat]) -> Vec<(&str, ChatStatus)> {
    chats.iter().map(|chat| (chat.name.as_str(), chat.status)).collect()
}

async fn next_chats(updates: &mut ChatUpdates) -> Vec<Chat> {
    within(updates.next()).await.expect("還連著").unwrap()
}

/// 已經訂閱這些 Pane 的狀態。
async fn watching(herdr: &FakeHerdr, panes: &[&str]) {
    herdr
        .wait_until(|herdr| {
            let subscribed = herdr.last_subscription();
            panes.iter().all(|pane| subscribed.iter().any(|(_, id)| id.as_deref() == Some(*pane)))
        })
        .await;
}

async fn a_chat_names_its_agent_and_keeps_its_tab_when_the_agent_is_started_again(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "done")]).await).await;
    let connection = host.connect(way).await;
    let before = within(connection.chats()).await.unwrap().remove(0);
    assert_eq!(before.agent.as_deref(), Some("Claude Code"));

    let mut restarted = panes(&[("w1:p1", "idle")]);
    let agent = &mut restarted["result"]["snapshot"]["agents"][0];
    agent["pane_id"] = json!("w1:p7");
    agent["agent"] = json!("codex");
    agent["agent_session"] = json!({"source": "herdr:codex", "agent": "codex", "kind": "id", "value": "another-session"});
    host.herdr.set_reply("session.snapshot", restarted);

    let after = within(connection.chats()).await.unwrap().remove(0);
    assert_eq!(after.agent.as_deref(), Some("Codex"));
    assert_ne!((&after.id, &after.conversation), (&before.id, &before.conversation));
    assert_eq!(after.tab, before.tab);
    assert_eq!(TabId::from(before.tab.as_str().to_owned()), after.tab, "存起來再讀回也對得到");
}

async fn watched_chats_get_the_last_message_of_each_conversation(way: Way) {
    let home = Home::new();
    home.write(&user("u1", "**整理**一下"));
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();

    assert_eq!(next_chats(&mut updates).await[0].last_message, None, "列表先給");
    let message = LastMessage {
        text: "整理一下".to_owned(),
        sent_at: Some("2026-12-03T01:00:00.000Z".to_owned()),
        from_user: true,
        may_contain_secret: Some(false),
    };
    assert_eq!(next_chats(&mut updates).await[0].last_message, Some(message));

    watching(&host.herdr, &["w1:p1"]).await;
    home.append(&user("u2", "再一次"));
    status_changes(&host.herdr, &[("w1:p1", "done")], "w1:p1");
    assert_eq!(next_chats(&mut updates).await[0].last_message.as_ref().unwrap().text, "整理一下");
    assert_eq!(next_chats(&mut updates).await[0].last_message.as_ref().unwrap().text, "再一次");
}

async fn the_host_judges_whether_a_last_message_may_hold_a_secret(way: Way) {
    let file: Value = serde_json::from_str(include_str!("../../../protocol/push-preview-cases.json")).unwrap();
    let cases = file["cases"].as_array().unwrap();
    let names: Vec<String> = (1..=cases.len()).map(|number| format!("w1:p{number}")).collect();
    let home = Home::new();
    for (pane, case) in names.iter().zip(cases) {
        let line = json!({"type": "assistant", "uuid": "a1", "timestamp": "2026-12-03T01:00:00.000Z",
                          "message": {"role": "assistant", "content": [{"type": "text", "text": case["text"]}]}});
        home.write_for(pane, &format!("{line}\n"));
    }
    let agents: Vec<(&str, &str)> = names.iter().map(|pane| (pane.as_str(), "done")).collect();
    let host = RelayHost::start_with(herdr_with(&agents).await, home.configure()).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();

    let chats = loop {
        let chats = next_chats(&mut updates).await;
        if chats.iter().all(|chat| chat.last_message.is_some()) {
            break chats;
        }
    };

    assert_eq!(chats.len(), cases.len());
    for (chat, case) in chats.iter().zip(cases) {
        let message = chat.last_message.as_ref().unwrap();
        assert_eq!(message.may_contain_secret, case["may_contain_secret"].as_bool(), "{}", case["name"]);
        assert!(!message.text.contains(|shown: char| shown.is_control() || "\u{200e}\u{202e}".contains(shown)));
    }
    let written = format!("{chats:?}{}", host.log());
    assert!(!written.contains("hunter2") && !written.contains("AKIAIOSFODNN7EXAMPLE"));
}

async fn watched_chats_follow_status_changes_and_new_agents(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p1", ChatStatus::Working)]);
    watching(&host.herdr, &["w1:p1"]).await;

    status_changes(&host.herdr, &[("w1:p1", "blocked")], "w1:p1");
    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p1", ChatStatus::NeedsYou)]);

    host.herdr.set_reply("session.snapshot", panes(&[("w1:p1", "blocked"), ("w1:p2", "idle")]));
    host.herdr
        .push_event(json!({"event": "pane_agent_detected", "data": {"pane": {"pane_id": "w1:p2", "agent": "claude"}}}));
    assert_eq!(
        statuses(&next_chats(&mut updates).await),
        [("w1:p1", ChatStatus::NeedsYou), ("w1:p2", ChatStatus::Idle)]
    );
    watching(&host.herdr, &["w1:p1", "w1:p2"]).await;

    status_changes(&host.herdr, &[("w1:p1", "blocked"), ("w1:p2", "done")], "w1:p2");
    assert_eq!(
        statuses(&next_chats(&mut updates).await),
        [("w1:p1", ChatStatus::NeedsYou), ("w1:p2", ChatStatus::Done)]
    );
}

async fn watched_chats_catch_up_after_the_connection_drops(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;
    watching(&host.herdr, &["w1:p1"]).await;

    host.drop_client().await;
    status_changes(&host.herdr, &[("w1:p1", "done")], "w1:p1");

    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p1", ChatStatus::Done)]);
    if way == Way::Relay {
        assert!(host.log().contains("relay app resumed"), "{}", host.log());
    }
}

/// 跑完一輪又回到原來的狀態:兩個事件一起到,列表和之前一樣。
fn a_whole_turn(herdr: &FakeHerdr, pane: &str) {
    for status in ["working", "idle"] {
        herdr.push_event(json!({"event": "pane_agent_status_changed", "data": {"pane_id": pane, "agent_status": status}}));
    }
}

async fn a_turn_that_ended_as_it_began_still_updates_the_last_message(way: Way) {
    let home = Home::new();
    home.write(&user("u1", "一"));
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;
    next_chats(&mut updates).await;
    watching(&host.herdr, &["w1:p1"]).await;

    home.append(&user("u2", "二"));
    a_whole_turn(&host.herdr, "w1:p1");
    assert_eq!(next_chats(&mut updates).await[0].last_message.as_ref().unwrap().text, "二");

    host.drop_client().await;
    home.append(&user("u3", "三"));
    a_whole_turn(&host.herdr, "w1:p1");
    assert_eq!(next_chats(&mut updates).await[0].last_message.as_ref().unwrap().text, "三");
    if way == Way::Relay {
        assert!(host.log().contains("relay app resumed"), "{}", host.log());
    }
}

async fn a_chat_closed_while_the_connection_was_away_is_gone_and_the_others_go_on(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "idle"), ("w1:p2", "working")]).await).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;
    watching(&host.herdr, &["w1:p1", "w1:p2"]).await;

    host.drop_client().await;
    host.herdr.set_reply("session.snapshot", panes(&[("w1:p2", "working")]));
    host.herdr.push_event(json!({"event": "pane_exited", "data": {"pane_id": "w1:p1"}}));
    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p2", ChatStatus::Working)]);

    host.herdr
        .wait_until(|herdr| !herdr.last_subscription().iter().any(|(_, pane)| pane.as_deref() == Some("w1:p1")))
        .await;
    status_changes(&host.herdr, &[("w1:p2", "done")], "w1:p2");
    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p2", ChatStatus::Done)]);
}

async fn a_chat_that_closes_before_the_subscription_is_not_a_herdr_failure(way: Way) {
    let herdr = herdr_with(&[("w1:p1", "idle"), ("w1:p2", "idle")]).await;
    let host = RelayHost::start(herdr).await;
    let connection = host.connect(way).await;
    let gate = host.herdr.hold_next("events.subscribe");
    let gone = json!({"id": "", "error": {"code": "pane_not_found", "message": "pane w1:p1 not found"}});
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;
    host.herdr.reply_once("events.subscribe", gone);
    host.herdr.set_reply("session.snapshot", panes(&[("w1:p2", "idle")]));
    gate.release();

    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p2", ChatStatus::Idle)]);
    watching(&host.herdr, &["w1:p2"]).await;
    status_changes(&host.herdr, &[("w1:p2", "blocked")], "w1:p2");
    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p2", ChatStatus::NeedsYou)]);
}

async fn chats_are_read_again_when_asked_even_without_herdr_events(way: Way) {
    let home = Home::new();
    home.write(&user("u1", "一"));
    let host = host_with_conversation(&home).await;
    let unknown = json!({"id": "", "error": {"code": "invalid_request", "message": "invalid request: unknown variant `events.subscribe`"}});
    host.herdr.set_reply("events.subscribe", unknown);
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;
    next_chats(&mut updates).await;

    home.append(&user("u2", "二"));
    host.herdr.set_reply("session.snapshot", panes(&[("w1:p1", "done")]));
    assert_eq!(within(updates.refresher().refresh()).await, Ok(()));

    assert_eq!(next_chats(&mut updates).await[0].last_message.as_ref().unwrap().text, "一");
    let read = next_chats(&mut updates).await.remove(0);
    assert_eq!((read.status, read.last_message.unwrap().text.as_str()), (ChatStatus::Done, "二"));
}

async fn watched_chats_start_over_when_the_host_forgot_the_session(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    let before = next_chats(&mut updates).await;
    watching(&host.herdr, &["w1:p1"]).await;

    host.herdr.set_reply("session.snapshot", panes(&[("w1:p1", "blocked")]));
    let host = host.restart().await;
    let after = next_chats(&mut updates).await;
    assert_eq!(statuses(&after), [("w1:p1", ChatStatus::NeedsYou)]);
    assert_eq!(after[0].id, before[0].id, "同一筆聊天的識別不變");

    host.herdr.wait_until(|herdr| herdr.open_subscriptions() > 0).await;
    status_changes(&host.herdr, &[("w1:p1", "idle")], "w1:p1");
    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p1", ChatStatus::Idle)]);
}

async fn watching_ends_with_the_connection(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect(way).await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;

    within(connection.close()).await;

    assert!(within(updates.next()).await.is_none());
}

/// 主機的家目錄;`w1:p1` 的對話紀錄在這裡。
pub(crate) struct Home(TempDir);

impl Home {
    pub(crate) fn new() -> Home {
        Home(tempfile::tempdir().unwrap())
    }

    pub(crate) fn configure(&self) -> impl Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync + 'static {
        let home = self.0.path().to_owned();
        move |config| HostServiceConfig {
            transcripts: TranscriptEnvironment {
                home: Some(home.clone()),
                claude_task_directory: Some(home.join("claude-tmp")),
                ..TranscriptEnvironment::default()
            },
            ..config
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.path()
    }

    pub(crate) fn transcript(&self) -> PathBuf {
        self.0.path().join(".claude/projects/-Users-demo-Projects-ledger/session-w1-p1.jsonl")
    }

    pub(crate) fn write(&self, lines: &str) {
        self.write_for("w1:p1", lines);
    }

    pub(crate) fn write_for(&self, pane: &str, lines: &str) {
        let folder = self.transcript().parent().unwrap().to_owned();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("session-{}.jsonl", pane.replace(':', "-"))), lines).unwrap();
    }

    pub(crate) fn append(&self, lines: &str) {
        append(&self.transcript(), lines);
    }
}

fn append(path: &Path, lines: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(lines.as_bytes()).unwrap();
}

pub(crate) fn user(id: &str, text: &str) -> String {
    json!({"type": "user", "uuid": id, "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": "user", "content": text}}).to_string() + "\n"
}

fn user_lines(ids: std::ops::Range<usize>) -> String {
    ids.map(|id| user(&format!("m{id}"), "一句")).collect()
}

pub(crate) fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|message| message.id.as_str()).collect()
}

async fn next_change(conversation: &mut Conversation) -> ConversationChange {
    within(conversation.next()).await.expect("還連著").unwrap()
}

pub(crate) async fn replaced(conversation: &mut Conversation) -> (Vec<Message>, bool) {
    match next_change(conversation).await {
        ConversationChange::Replaced { messages, has_older } => (messages, has_older),
        other => panic!("應該整份換掉:{other:?}"),
    }
}

pub(crate) async fn newer(conversation: &mut Conversation) -> Vec<Message> {
    match next_change(conversation).await {
        ConversationChange::Newer(messages) => messages,
        other => panic!("應該接在後面:{other:?}"),
    }
}

async fn older(conversation: &mut Conversation) -> (Vec<Message>, bool) {
    match next_change(conversation).await {
        ConversationChange::Older { messages, has_older } => (messages, has_older),
        other => panic!("應該接在前面:{other:?}"),
    }
}

pub(crate) async fn host_with_conversation(home: &Home) -> RelayHost {
    RelayHost::start_with(herdr_with(&[("w1:p1", "idle")]).await, home.configure()).await
}

pub(crate) async fn open_first(connection: &Connection) -> Conversation {
    let chats = within(connection.chats()).await.unwrap();
    connection.conversation(chats[0].conversation.as_ref().unwrap())
}

async fn an_opened_conversation_gives_the_latest_messages_then_new_ones(way: Way) {
    let home = Home::new();
    home.write(&user("u1", "整理一下"));
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut conversation = open_first(&connection).await;

    let expected = Message {
        id: "u1".to_owned(),
        role: Role::User,
        sent_at: Some("2026-12-03T01:00:00.000Z".to_owned()),
        parts: vec![Part::Text("整理一下".to_owned())],
    };
    assert_eq!(replaced(&mut conversation).await, (vec![expected], false));

    home.append(&user("u2", "再一次"));
    assert_eq!(ids(&newer(&mut conversation).await), ["u2"]);
}

async fn older_pages_reach_the_beginning_of_the_conversation(way: Way) {
    let home = Home::new();
    home.write(&user_lines(0..450));
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut conversation = open_first(&connection).await;

    let (mut all, mut has_older) = replaced(&mut conversation).await;
    assert!(has_older);
    while has_older {
        conversation.load_older();
        let (messages, more) = older(&mut conversation).await;
        all.splice(0..0, messages);
        has_older = more;
    }

    let expected: Vec<String> = (0..450).map(|id| format!("m{id}")).collect();
    assert_eq!(ids(&all), expected);
}

async fn a_conversation_continues_where_it_was_after_a_drop_and_after_the_host_forgot_the_session(way: Way) {
    let home = Home::new();
    home.write(&user("u1", "一"));
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut conversation = open_first(&connection).await;
    replaced(&mut conversation).await;

    host.drop_client().await;
    home.append(&user("u2", "二"));
    assert_eq!(ids(&newer(&mut conversation).await), ["u2"]);

    let _host = host.restart().await;
    home.append(&user("u3", "三"));
    assert_eq!(ids(&newer(&mut conversation).await), ["u3"], "只補漏掉的");
}

async fn a_cursor_the_host_no_longer_accepts_replaces_the_messages(way: Way) {
    let home = Home::new();
    home.write(&user_lines(0..450));
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut conversation = open_first(&connection).await;
    replaced(&mut conversation).await;

    home.write(&user("n1", "重寫過"));

    let (messages, has_older) = replaced(&mut conversation).await;
    assert_eq!((ids(&messages), has_older), (vec!["n1"], false));
}

async fn a_conversation_without_content_says_so_and_appears_once_it_exists(way: Way) {
    let home = Home::new();
    let host = host_with_conversation(&home).await;
    let connection = host.connect(way).await;
    let mut conversation = open_first(&connection).await;
    assert_eq!(within(conversation.next()).await, Some(Err(Error::ConversationUnavailable)));

    home.write(&user("u1", "開始"));

    assert_eq!(ids(&replaced(&mut conversation).await.0), ["u1"]);
}

async fn herdr_for_prompts() -> FakeHerdr {
    let herdr = herdr_with(&[("w1:p1", "idle")]).await;
    let mut prompted = recorded("agent.prompt.ndjson");
    prompted["result"]["delivery"] = json!("written_to_pty");
    herdr.set_reply("agent.prompt", prompted);
    herdr.set_reply("agent.wait", recorded("agent.wait.matched.ndjson"));
    herdr
}

pub(crate) async fn first_chat(connection: &Connection) -> Chat {
    within(connection.chats()).await.unwrap().remove(0)
}

fn sending(connection: &Arc<Connection>, message: &Arc<OutgoingMessage>) -> JoinHandle<Result<Delivery, Error>> {
    let (connection, message) = (connection.clone(), message.clone());
    tokio::spawn(async move { connection.send(&message).await })
}

async fn a_message_is_sent_to_the_chat_and_confirmed(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;

    let delivery = within(connection.send(&OutgoingMessage::to(&chat, "下一步\n第二行").unwrap())).await;

    assert_eq!(delivery, Ok(Delivery::Confirmed));
    let requests = host.herdr.requests();
    let prompt = requests.iter().find(|request| request["method"] == "agent.prompt").unwrap();
    assert_eq!(
        (&prompt["params"]["target"], &prompt["params"]["text"]),
        (&json!("w1:p1"), &json!("下一步\n第二行"))
    );
}

async fn a_message_interrupted_by_a_drop_is_delivered_once(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let connection = Arc::new(host.connect(way).await);
    let message = Arc::new(OutgoingMessage::to(&first_chat(&connection).await, "只要一次").unwrap());
    let gate = host.herdr.hold_next("agent.prompt");
    let sending = sending(&connection, &message);
    host.herdr.wait_until(|herdr| herdr.count("agent.prompt") == 1).await;

    host.drop_client().await;
    gate.release();

    assert_eq!(within(sending).await.unwrap(), Ok(Delivery::Confirmed));
    assert_eq!(within(connection.send(&message)).await, Ok(Delivery::Confirmed), "同一則再送一次也不會重做");
    assert_eq!(host.herdr.count("agent.prompt"), 1);
}

async fn a_message_the_host_was_working_on_when_it_restarted_has_an_unknown_outcome(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let connection = Arc::new(host.connect(way).await);
    let message = Arc::new(OutgoingMessage::to(&first_chat(&connection).await, "做到一半").unwrap());
    let _gate = host.herdr.hold_next("agent.prompt");
    let sending = sending(&connection, &message);
    host.herdr.wait_until(|herdr| herdr.count("agent.prompt") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(sending).await.unwrap(), Err(Error::OutcomeUnknown));
    assert_eq!(host.herdr.count("agent.prompt"), 1, "不自動重做");
}

/// 送出一則訊息,在 herdr 收到、主機還沒有結果時關掉 app;回存起來的訊息。
async fn closed_while_sending(host: &RelayHost, way: Way, credentials: &Credentials) -> String {
    let connection = Arc::new(host.reopen(way, credentials).await);
    let message = Arc::new(OutgoingMessage::to(&first_chat(&connection).await, "只要一次").unwrap());
    let saved = message.to_saved_string();
    let sending = sending(&connection, &message);
    host.herdr.wait_until(|herdr| herdr.count("agent.prompt") == 1).await;
    sending.abort();
    let _ = sending.await;
    drop(connection);
    saved
}

async fn a_message_saved_before_the_app_closed_is_not_given_to_the_agent_twice(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let credentials = host.join(way).await;
    let gate = host.herdr.hold_next("agent.prompt");
    let saved = closed_while_sending(&host, way, &credentials).await;
    gate.release();

    let restored = OutgoingMessage::from_saved_string(&saved).unwrap();
    let reopened = host.reopen(way, &credentials).await;
    assert_eq!(within(reopened.send(&restored)).await, Ok(Delivery::Confirmed), "已經送達");
    drop(reopened);

    let host = host.restart().await;
    let restored = OutgoingMessage::from_saved_string(&restored.to_saved_string()).unwrap();
    let reopened = host.reopen(way, &credentials).await;
    assert_eq!(within(reopened.send(&restored)).await, Ok(Delivery::Confirmed), "主機重新啟動後還記得");
    assert_eq!(host.herdr.count("agent.prompt"), 1);
}

async fn a_saved_message_the_host_was_working_on_when_it_restarted_is_not_said_to_be_delivered(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let credentials = host.join(way).await;
    let _gate = host.herdr.hold_next("agent.prompt");
    let saved = closed_while_sending(&host, way, &credentials).await;

    let host = host.restart().await;
    let reopened = host.reopen(way, &credentials).await;
    let restored = OutgoingMessage::from_saved_string(&saved).unwrap();
    assert_eq!(within(reopened.send(&restored)).await, Err(Error::OutcomeUnknown));
    assert_eq!(host.herdr.count("agent.prompt"), 1);
}

async fn a_saved_message_the_host_never_got_is_sent_once(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let credentials = host.join(way).await;
    let connection = host.reopen(way, &credentials).await;
    let saved = OutgoingMessage::to(&first_chat(&connection).await, "還沒送").unwrap().to_saved_string();
    drop(connection);

    let reopened = host.reopen(way, &credentials).await;
    for _ in 0..2 {
        let restored = OutgoingMessage::from_saved_string(&saved).unwrap();
        assert_eq!(within(reopened.send(&restored)).await, Ok(Delivery::Confirmed));
    }
    assert_eq!(host.herdr.count("agent.prompt"), 1);
}

async fn a_message_that_was_not_sent_says_why(way: Way) {
    let host = RelayHost::start(herdr_for_prompts().await).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;
    host.herdr.reply_once(
        "agent.prompt",
        json!({"id": "", "error": {"code": "agent_blocked", "message": "agent is waiting"}}),
    );
    let blocked = within(connection.send(&OutgoingMessage::to(&chat, "一").unwrap())).await;
    assert_eq!(blocked, Err(Error::NeedsAnswer));
    let unsupported = json!({"code": "invalid_request", "message": "invalid request: unknown variant `agent.prompt`, expected one of"});
    for error in [
        unsupported,
        json!({"code": "pane_not_found", "message": ""}),
        json!({"code": "agent_not_ready", "message": ""}),
    ] {
        host.herdr.reply_once("agent.prompt", json!({"id": "", "error": error}));
        let refused = within(connection.send(&OutgoingMessage::to(&chat, "一").unwrap())).await;
        assert_eq!(refused, Err(Error::HerdrFailed), "既有操作的原因不變:{error}");
    }

    let mut another = panes(&[("w1:p1", "idle")]);
    another["result"]["snapshot"]["agents"][0]["agent_session"]["value"] = json!("another-session");
    host.herdr.set_reply("session.snapshot", another);
    let changed = within(connection.send(&OutgoingMessage::to(&chat, "二").unwrap())).await;
    assert_eq!(changed, Err(Error::ChatChanged));

    let watcher = host.connect_read_only(way).await;
    let refused = within(watcher.send(&OutgoingMessage::to(&chat, "三").unwrap())).await;
    assert_eq!(refused, Err(Error::ReadOnly));
    assert_eq!(host.herdr.count("agent.prompt"), 4, "後兩則沒有交給 herdr");
}

/// `w1:p1` 正在工作;`screens` 是主機依序讀到的畫面。
pub(crate) async fn herdr_for_stopping(agent: &str, screens: &[&str]) -> FakeHerdr {
    let mut snapshot = panes(&[("w1:p1", "working")]);
    let entry = &mut snapshot["result"]["snapshot"]["agents"][0];
    entry["agent"] = json!(agent);
    entry["agent_session"]["agent"] = json!(agent);
    let herdr = herdr_with(&[]).await;
    herdr.set_reply("session.snapshot", snapshot);
    herdr.set_reply("pane.send_keys", json!({"id": "", "result": {"type": "ok"}}));
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/agent-stop-screens");
    herdr.script_screens(
        screens
            .iter()
            .map(|name| std::fs::read_to_string(directory.join(format!("{name}.txt"))).unwrap())
            .collect(),
    );
    herdr
}

pub(crate) fn sent_keys(herdr: &FakeHerdr) -> Vec<Value> {
    let requests = herdr.requests().into_iter();
    requests
        .filter(|request| request["method"] == "pane.send_keys")
        .map(|request| request["params"]["keys"].clone())
        .collect()
}

async fn an_agent_is_stopped_and_what_still_runs_is_reported(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("claude", &["main-running", "background-stopped"]).await).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;

    let expected = StopReport {
        outcome: StopOutcome::Stopped,
        background_agents: Some(0),
        background_commands: Some(0),
    };
    assert_eq!(within(connection.stop(&chat)).await, Ok(expected));
    assert_eq!(sent_keys(&host.herdr), [json!(["esc"])]);

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.stop(&chat)).await, Err(Error::ReadOnly));
    assert_eq!(sent_keys(&host.herdr).len(), 1);
}

async fn an_agent_the_host_cannot_stop_is_interrupted_only_while_it_works(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("codex", &[]).await).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;

    assert_eq!(within(connection.stop(&chat)).await.unwrap().outcome, StopOutcome::Requested);
    assert_eq!(sent_keys(&host.herdr), [json!(["esc"])]);

    let mut idle = panes(&[("w1:p1", "idle")]);
    idle["result"]["snapshot"]["agents"][0]["agent"] = json!("codex");
    host.herdr.set_reply("session.snapshot", idle);
    assert_eq!(within(connection.stop(&chat)).await.unwrap().outcome, StopOutcome::NothingRunning);
    assert_eq!(sent_keys(&host.herdr).len(), 1);
}

async fn a_stop_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("claude", &["main-running"]).await).await;
    let connection = Arc::new(host.connect(way).await);
    let chat = first_chat(&connection).await;
    let _gate = host.herdr.hold_next("pane.send_keys");
    let stopping = tokio::spawn({
        let connection = connection.clone();
        async move { connection.stop(&chat).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("pane.send_keys") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(stopping).await.unwrap(), Err(Error::OutcomeUnknown));
    within(connection.chats()).await.unwrap();
    assert_eq!(host.herdr.count("pane.send_keys"), 1);
}

async fn a_working_agent_is_force_stopped_with_one_ctrl_c(way: Way) {
    for agent in ["claude", "codex"] {
        let host = RelayHost::start(herdr_for_stopping(agent, &[]).await).await;
        let connection = host.connect(way).await;
        let chat = first_chat(&connection).await;

        assert_eq!(within(connection.force_stop(&chat)).await, Ok(ForceStopOutcome::Requested));
        assert_eq!(sent_keys(&host.herdr), [json!(["ctrl+c"])]);

        let watcher = host.connect_read_only(way).await;
        assert_eq!(within(watcher.force_stop(&chat)).await, Err(Error::ReadOnly));
        assert_eq!(sent_keys(&host.herdr).len(), 1);
    }
}

async fn an_agent_that_stopped_waits_or_changed_is_not_force_stopped(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("claude", &[]).await).await;
    let connection = host.connect(way).await;
    let chat = first_chat(&connection).await;
    for (status, expected) in [
        ("idle", ForceStopOutcome::NothingRunning),
        ("done", ForceStopOutcome::NothingRunning),
        ("blocked", ForceStopOutcome::NeedsAnswer),
        ("unknown", ForceStopOutcome::Unclear),
    ] {
        host.herdr.set_reply("session.snapshot", panes(&[("w1:p1", status)]));
        assert_eq!(within(connection.force_stop(&chat)).await, Ok(expected), "{status}");
    }

    let mut another_session = panes(&[("w1:p1", "working")]);
    another_session["result"]["snapshot"]["agents"][0]["agent_session"]["value"] = json!("another-session");
    let mut another_agent = panes(&[("w1:p1", "working")]);
    another_agent["result"]["snapshot"]["agents"][0]["agent"] = json!("codex");
    for changed in [another_session, another_agent, panes(&[("w1:p2", "working")])] {
        host.herdr.set_reply("session.snapshot", changed);
        assert_eq!(within(connection.force_stop(&chat)).await, Err(Error::ChatChanged));
    }

    let mut unnamed = panes(&[("w1:p1", "working")]);
    unnamed["result"]["snapshot"]["agents"][0].as_object_mut().unwrap().remove("agent_session");
    host.herdr.set_reply("session.snapshot", unnamed);
    let without_session = first_chat(&connection).await;
    assert_eq!(within(connection.force_stop(&without_session)).await, Ok(ForceStopOutcome::Unclear));
    host.herdr.set_reply("session.snapshot", panes(&[("w1:p1", "working")]));
    assert_eq!(within(connection.force_stop(&without_session)).await, Err(Error::ChatChanged));
    assert_eq!(sent_keys(&host.herdr), Vec::<Value>::new());
}

async fn an_agent_replaced_while_it_is_force_stopped_does_not_get_the_key(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("claude", &[]).await).await;
    let connection = Arc::new(host.connect(way).await);
    let chat = first_chat(&connection).await;
    let mut replaced = panes(&[("w1:p1", "working")]);
    replaced["result"]["snapshot"]["agents"][0]["agent_session"]["value"] = json!("another-session");
    host.herdr.reply_once("session.snapshot", panes(&[("w1:p1", "working")]));
    host.herdr.set_reply("session.snapshot", replaced);

    assert_eq!(within(connection.force_stop(&chat)).await, Err(Error::ChatChanged));
    assert_eq!(sent_keys(&host.herdr), Vec::<Value>::new());
}

async fn a_force_stop_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_for_stopping("claude", &[]).await).await;
    let connection = Arc::new(host.connect(way).await);
    let chat = first_chat(&connection).await;
    let _gate = host.herdr.hold_next("pane.send_keys");
    let stopping = tokio::spawn({
        let connection = connection.clone();
        async move { connection.force_stop(&chat).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("pane.send_keys") == 1).await;

    let host = host.restart().await;

    assert_eq!(within(stopping).await.unwrap(), Err(Error::OutcomeUnknown));
    within(connection.chats()).await.unwrap();
    assert_eq!(host.herdr.count("pane.send_keys"), 1);
}

crate::each_way! {
    a_connection_tells_what_the_host_supports_and_whether_the_device_is_read_only
    a_chat_names_its_agent_and_keeps_its_tab_when_the_agent_is_started_again
    watched_chats_get_the_last_message_of_each_conversation
    a_turn_that_ended_as_it_began_still_updates_the_last_message
    a_chat_closed_while_the_connection_was_away_is_gone_and_the_others_go_on
    a_chat_that_closes_before_the_subscription_is_not_a_herdr_failure
    chats_are_read_again_when_asked_even_without_herdr_events
    the_host_judges_whether_a_last_message_may_hold_a_secret
    watched_chats_follow_status_changes_and_new_agents
    watched_chats_catch_up_after_the_connection_drops
    watched_chats_start_over_when_the_host_forgot_the_session
    watching_ends_with_the_connection
    an_opened_conversation_gives_the_latest_messages_then_new_ones
    older_pages_reach_the_beginning_of_the_conversation
    a_conversation_continues_where_it_was_after_a_drop_and_after_the_host_forgot_the_session
    a_cursor_the_host_no_longer_accepts_replaces_the_messages
    a_conversation_without_content_says_so_and_appears_once_it_exists
    a_message_is_sent_to_the_chat_and_confirmed
    a_message_interrupted_by_a_drop_is_delivered_once
    a_message_the_host_was_working_on_when_it_restarted_has_an_unknown_outcome
    a_message_saved_before_the_app_closed_is_not_given_to_the_agent_twice
    a_saved_message_the_host_was_working_on_when_it_restarted_is_not_said_to_be_delivered
    a_saved_message_the_host_never_got_is_sent_once
    a_message_that_was_not_sent_says_why
    an_agent_is_stopped_and_what_still_runs_is_reported
    an_agent_the_host_cannot_stop_is_interrupted_only_while_it_works
    a_stop_whose_outcome_is_unknown_is_not_repeated
    a_working_agent_is_force_stopped_with_one_ctrl_c
    an_agent_that_stopped_waits_or_changed_is_not_force_stopped
    an_agent_replaced_while_it_is_force_stopped_does_not_get_the_key
    a_force_stop_whose_outcome_is_unknown_is_not_repeated
}

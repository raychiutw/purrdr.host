//! 中繼 client 連上之後的操作:只用 client 的公開介面,對面是行程內真的主機服務加假中繼,herdr 是假的。

use crate::support;

use std::path::{Path, PathBuf};

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{Capability, Chat, ChatStatus, ChatUpdates, Conversation, ConversationChange, Error, Message, Part, Role};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, within};
use support::{FakeHerdr, recorded};
use tempfile::TempDir;

async fn recorded_herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await
}

#[tokio::test]
async fn a_connection_tells_what_the_host_supports_and_whether_the_device_is_read_only() {
    let host = RelayHost::start(recorded_herdr().await).await;

    let full = host.connect().await;
    let read_only = host.connect_read_only().await;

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
fn panes(agents: &[(&str, &str)]) -> Value {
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

async fn herdr_with(agents: &[(&str, &str)]) -> FakeHerdr {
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

#[tokio::test]
async fn watched_chats_follow_status_changes_and_new_agents() {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect().await;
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

#[tokio::test]
async fn watched_chats_catch_up_after_the_connection_drops() {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect().await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;
    watching(&host.herdr, &["w1:p1"]).await;

    host.drop_client().await;
    status_changes(&host.herdr, &[("w1:p1", "done")], "w1:p1");

    assert_eq!(statuses(&next_chats(&mut updates).await), [("w1:p1", ChatStatus::Done)]);
    assert!(host.log().contains("relay app resumed"), "{}", host.log());
}

#[tokio::test]
async fn watched_chats_start_over_when_the_host_forgot_the_session() {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect().await;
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

#[tokio::test]
async fn watching_ends_with_the_connection() {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "working")]).await).await;
    let connection = host.connect().await;
    let mut updates = connection.watch_chats();
    next_chats(&mut updates).await;

    within(connection.close()).await;

    assert!(within(updates.next()).await.is_none());
}

/// 主機的家目錄;`w1:p1` 的對話紀錄在這裡。
struct Home(TempDir);

impl Home {
    fn new() -> Home {
        Home(tempfile::tempdir().unwrap())
    }

    fn configure(&self) -> impl Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync + 'static {
        let home = self.0.path().to_owned();
        move |config| HostServiceConfig {
            transcripts: TranscriptEnvironment {
                home: Some(home.clone()),
                ..TranscriptEnvironment::default()
            },
            ..config
        }
    }

    fn transcript(&self) -> PathBuf {
        self.0.path().join(".claude/projects/-Users-demo-Projects-ledger/session-w1-p1.jsonl")
    }

    fn write(&self, lines: &str) {
        std::fs::create_dir_all(self.transcript().parent().unwrap()).unwrap();
        std::fs::write(self.transcript(), lines).unwrap();
    }

    fn append(&self, lines: &str) {
        append(&self.transcript(), lines);
    }
}

fn append(path: &Path, lines: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(lines.as_bytes()).unwrap();
}

fn user(id: &str, text: &str) -> String {
    json!({"type": "user", "uuid": id, "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": "user", "content": text}}).to_string() + "\n"
}

fn user_lines(ids: std::ops::Range<usize>) -> String {
    ids.map(|id| user(&format!("m{id}"), "一句")).collect()
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|message| message.id.as_str()).collect()
}

async fn next_change(conversation: &mut Conversation) -> ConversationChange {
    within(conversation.next()).await.expect("還連著").unwrap()
}

async fn replaced(conversation: &mut Conversation) -> (Vec<Message>, bool) {
    match next_change(conversation).await {
        ConversationChange::Replaced { messages, has_older } => (messages, has_older),
        other => panic!("應該整份換掉:{other:?}"),
    }
}

async fn newer(conversation: &mut Conversation) -> Vec<Message> {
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

async fn host_with_conversation(home: &Home) -> RelayHost {
    RelayHost::start_with(herdr_with(&[("w1:p1", "idle")]).await, home.configure()).await
}

async fn open_first(connection: &purrdr_relay_client::Connection) -> Conversation {
    let chats = within(connection.chats()).await.unwrap();
    connection.conversation(chats[0].conversation.as_ref().unwrap())
}

#[tokio::test]
async fn an_opened_conversation_gives_the_latest_messages_then_new_ones() {
    let home = Home::new();
    home.write(&user("u1", "整理一下"));
    let host = host_with_conversation(&home).await;
    let connection = host.connect().await;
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

#[tokio::test]
async fn older_pages_reach_the_beginning_of_the_conversation() {
    let home = Home::new();
    home.write(&user_lines(0..450));
    let host = host_with_conversation(&home).await;
    let connection = host.connect().await;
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

#[tokio::test]
async fn a_conversation_continues_where_it_was_after_a_drop_and_after_the_host_forgot_the_session() {
    let home = Home::new();
    home.write(&user("u1", "一"));
    let host = host_with_conversation(&home).await;
    let connection = host.connect().await;
    let mut conversation = open_first(&connection).await;
    replaced(&mut conversation).await;

    host.drop_client().await;
    home.append(&user("u2", "二"));
    assert_eq!(ids(&newer(&mut conversation).await), ["u2"]);

    let _host = host.restart().await;
    home.append(&user("u3", "三"));
    assert_eq!(ids(&newer(&mut conversation).await), ["u3"], "只補漏掉的");
}

#[tokio::test]
async fn a_cursor_the_host_no_longer_accepts_replaces_the_messages() {
    let home = Home::new();
    home.write(&user_lines(0..450));
    let host = host_with_conversation(&home).await;
    let connection = host.connect().await;
    let mut conversation = open_first(&connection).await;
    replaced(&mut conversation).await;

    home.write(&user("n1", "重寫過"));

    let (messages, has_older) = replaced(&mut conversation).await;
    assert_eq!((ids(&messages), has_older), (vec!["n1"], false));
}

#[tokio::test]
async fn a_conversation_without_content_says_so_and_appears_once_it_exists() {
    let home = Home::new();
    let host = host_with_conversation(&home).await;
    let connection = host.connect().await;
    let mut conversation = open_first(&connection).await;
    assert_eq!(within(conversation.next()).await, Some(Err(Error::ConversationUnavailable)));

    home.write(&user("u1", "開始"));

    assert_eq!(ids(&replaced(&mut conversation).await.0), ["u1"]);
}

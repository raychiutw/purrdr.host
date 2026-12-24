//! 中繼 client 連上之後的操作:只用 client 的公開介面,對面是行程內真的主機服務加假中繼,herdr 是假的。

use crate::support;

use purrdr_relay_client::{Capability, Chat, ChatStatus, ChatUpdates};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, within};
use support::{FakeHerdr, recorded};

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
                   "agent_session": {"source": "herdr:claude", "agent": "claude", "kind": "id", "value": format!("session-of-{pane}")}})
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

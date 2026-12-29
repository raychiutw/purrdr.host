//! 以 client 讀取並跟著 Tab 的版面。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use purrdr_relay_client::{ChatStatus, PaneArea, PaneId, PanePlace, PaneSplit, SplitDirection, Tab, TabLayout, Workspace, WorkspaceUpdates};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{herdr_with, snapshot};

fn rect(x: i64, y: i64, width: i64, height: i64) -> Value {
    json!({"x": x, "y": y, "width": width, "height": height})
}

/// Tab `w1:t1` 左邊是 `w1:p1`,右邊是 `w1:p2`;左邊占 `ratio`。
fn side_by_side(ratio: f64, status: &str) -> Value {
    let places = &[("w1:t1", "w1:p1", Some(status)), ("w1:t1", "w1:p2", None)];
    let mut snapshot = snapshot(&[("w1", places)]);
    let left = (100.0 * ratio) as i64;
    snapshot["result"]["snapshot"]["layouts"] = json!([{
        "workspace_id": "w1", "tab_id": "w1:t1", "zoomed": false, "area": rect(0, 1, 100, 40), "focused_pane_id": "w1:p1",
        "panes": [
            {"pane_id": "w1:p1", "focused": true, "rect": rect(0, 1, left, 40)},
            {"pane_id": "w1:p2", "focused": false, "rect": rect(left, 1, 100 - left, 40)},
        ],
        "splits": [{"id": "split_0_root", "direction": "right", "ratio": ratio, "rect": rect(0, 1, 100, 40)}],
    }]);
    snapshot
}

async fn herdr_with_layout() -> FakeHerdr {
    let herdr = herdr_with(side_by_side(0.4, "working")).await;
    herdr.set_reply("events.subscribe", recorded("events.subscribe.started.ndjson"));
    herdr
}

fn area(left: u32, top: u32, columns: u32, rows: u32) -> PaneArea {
    PaneArea { left, top, columns, rows }
}

fn place(pane: &str, area: PaneArea) -> PanePlace {
    PanePlace {
        pane: PaneId::from(pane.to_owned()),
        area,
    }
}

fn layout(tab: &Tab) -> &TabLayout {
    tab.layout.as_ref().unwrap()
}

async fn a_tab_tells_how_its_panes_are_arranged(way: Way) {
    let host = RelayHost::start(herdr_with(recorded("session.snapshot.split.ndjson")).await).await;
    let connection = host.connect_read_only(way).await;

    let workspaces = within(connection.workspaces()).await.unwrap();

    let split = layout(&workspaces[0].tabs[0]);
    assert_eq!((split.columns, split.rows, split.zoomed), (120, 40, false));
    assert_eq!(
        split.panes,
        [
            place("w1:p1", area(0, 0, 48, 40)),
            place("w1:p2", area(48, 0, 72, 20)),
            place("w1:p3", area(48, 20, 72, 20)),
        ]
    );
    assert_eq!(
        split.splits,
        [
            PaneSplit {
                direction: SplitDirection::Right,
                first_permille: 400,
                area: area(0, 0, 120, 40)
            },
            PaneSplit {
                direction: SplitDirection::Down,
                first_permille: 500,
                area: area(48, 0, 72, 40)
            },
        ]
    );
    let alone = layout(&workspaces[0].tabs[1]);
    assert_eq!(
        (alone.panes.as_slice(), alone.splits.len()),
        (&[place("w1:p4", area(0, 0, 120, 40))] as &[_], 0)
    );
}

async fn an_offset_or_unfamiliar_layout_is_not_misread(way: Way) {
    let mut unfamiliar = side_by_side(0.4, "idle");
    unfamiliar["result"]["snapshot"]["layouts"][0]["splits"][0]["direction"] = json!("diagonal");
    let host = RelayHost::start(herdr_with(side_by_side(0.4, "idle")).await).await;
    let connection = host.connect(way).await;

    let workspaces = within(connection.workspaces()).await.unwrap();
    let offset = layout(&workspaces[0].tabs[0]);
    assert_eq!(offset.panes[1], place("w1:p2", area(40, 0, 60, 40)), "從 Tab 的左上角算起");

    host.herdr.set_reply("session.snapshot", unfamiliar);
    let workspaces = within(connection.workspaces()).await.unwrap();
    assert_eq!((&workspaces[0].tabs[0].layout, workspaces[0].tabs[0].panes.len()), (&None, 2));
}

async fn next(updates: &mut WorkspaceUpdates) -> Vec<Workspace> {
    within(updates.next()).await.expect("連線還在").unwrap()
}

/// 左邊占千分之幾、左邊 Agent 的狀態,與 Pane 數。
fn seen(workspaces: &[Workspace]) -> (u16, ChatStatus, usize) {
    let tab = &workspaces[0].tabs[0];
    (
        layout(tab).splits[0].first_permille,
        tab.panes[0].agent.as_ref().unwrap().status,
        tab.panes.len(),
    )
}

async fn following(herdr: &FakeHerdr) {
    herdr.wait_until(|herdr| herdr.open_subscriptions() > 0).await;
}

async fn a_layout_is_followed_while_it_changes(way: Way) {
    let host = RelayHost::start(herdr_with_layout().await).await;
    let connection = host.connect_read_only(way).await;
    let mut updates = connection.watch_workspaces();
    assert_eq!(seen(&next(&mut updates).await), (400, ChatStatus::Working, 2));
    following(&host.herdr).await;
    let subscribed = host.herdr.last_subscription();
    for event in ["layout.updated", "tab.created", "tab.closed", "pane.created", "pane.closed"] {
        assert!(subscribed.contains(&(event.to_owned(), None)), "{event}");
    }
    assert!(subscribed.contains(&("pane.agent_status_changed".to_owned(), Some("w1:p1".to_owned()))));

    host.herdr.set_reply("session.snapshot", side_by_side(0.7, "working"));
    host.herdr
        .push_event(json!({"event": "layout_updated", "data": {"workspace_id": "w1", "tab_id": "w1:t1"}}));
    assert_eq!(seen(&next(&mut updates).await), (700, ChatStatus::Working, 2));

    host.herdr.set_reply("session.snapshot", side_by_side(0.7, "blocked"));
    host.herdr
        .push_event(json!({"event": "pane_agent_status_changed", "data": {"pane_id": "w1:p1", "agent_status": "blocked"}}));
    assert_eq!(seen(&next(&mut updates).await), (700, ChatStatus::NeedsYou, 2));

    host.drop_client().await;
    host.herdr.set_reply("session.snapshot", side_by_side(0.5, "blocked"));
    host.herdr
        .push_event(json!({"event": "layout_updated", "data": {"workspace_id": "w1", "tab_id": "w1:t1"}}));
    assert_eq!(seen(&next(&mut updates).await), (500, ChatStatus::NeedsYou, 2));

    within(connection.close()).await;
    assert!(within(updates.next()).await.is_none());
}

async fn any_pane_with_an_agent_opens_as_a_chat(way: Way) {
    let places = &[("w1:t1", "w1:p1", Some("working")), ("w1:t1", "w1:p2", Some("idle")), ("w1:t1", "w1:p3", None)];
    let mut two_agents = snapshot(&[("w1", places)]);
    let session = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": "s2"});
    two_agents["result"]["snapshot"]["agents"][1]["agent_session"] = session;
    let host = RelayHost::start(herdr_with(two_agents).await).await;
    let connection = host.connect(way).await;

    let workspace = &within(connection.workspaces()).await.unwrap()[0];
    let chats = within(connection.chats()).await.unwrap();

    let chat = |pane: &str| workspace.chat(&PaneId::from(pane.to_owned()));
    assert_eq!(chat("w1:p1").as_ref(), Some(&chats[0]), "和聊天列表的是同一筆");
    let second = chat("w1:p2").unwrap();
    assert_eq!(
        (second.id.pane().as_str(), second.status, &second.tab),
        ("w1:p2", ChatStatus::Idle, &chats[0].tab)
    );
    assert!(second.conversation.is_some());
    assert_eq!((chat("w1:p3"), chat("w1:p9")), (None, None));
}

crate::each_way! {
    a_tab_tells_how_its_panes_are_arranged
    an_offset_or_unfamiliar_layout_is_not_misread
    a_layout_is_followed_while_it_changes
    any_pane_with_an_agent_opens_as_a_chat
}

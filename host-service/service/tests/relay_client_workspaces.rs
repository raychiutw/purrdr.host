//! 以 client 替 Workspace 改名與關閉 Workspace。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use std::sync::Arc;

use purrdr_relay_client::{ChatStatus, Error, Tab, WorkspaceId, WorkspaceUpdates};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{herdr_with, sent, snapshot};
use crate::relay_client_operations::{Home, user};

async fn herdr_with_workspaces() -> FakeHerdr {
    let first = &[("w1:t1", "w1:p1", Some("working")), ("w1:t1", "w1:p2", None), ("w1:t2", "w1:p3", Some("idle"))];
    let herdr = herdr_with(snapshot(&[("w1", first), ("w2", &[("w2:t1", "w2:p1", None)])])).await;
    herdr.set_reply("workspace.rename", recorded("workspace.rename.ndjson"));
    herdr.set_reply("workspace.close", recorded("workspace.close.ndjson"));
    herdr
}

fn workspace(id: &str) -> WorkspaceId {
    WorkspaceId::from(id.to_owned())
}

fn changes(herdr: &FakeHerdr) -> (usize, usize) {
    (herdr.count("workspace.rename"), herdr.count("workspace.close"))
}

async fn a_workspace_is_renamed_and_closed(way: Way) {
    let host = RelayHost::start(herdr_with_workspaces().await).await;
    let connection = host.connect(way).await;

    let renamed = within(connection.rename_workspace(&workspace("w1"), "帳本")).await;
    assert_eq!(renamed, Ok(Some("garden-notes".to_owned())), "主機實際使用的名稱");
    assert_eq!(within(connection.close_workspace(&workspace("w2"))).await, Ok(()));

    assert_eq!(sent(&host.herdr, "workspace.rename"), [json!({"workspace_id": "w1", "label": "帳本"})]);
    assert_eq!(sent(&host.herdr, "workspace.close"), [json!({"workspace_id": "w2"})]);
}

async fn what_closing_a_workspace_ends_is_known_beforehand(way: Way) {
    let host = RelayHost::start(herdr_with_workspaces().await).await;
    let connection = host.connect_read_only(way).await;

    let workspaces = within(connection.workspaces()).await.unwrap();

    let ends: Vec<_> = workspaces
        .iter()
        .map(|workspace| {
            let panes: Vec<_> = workspace.tabs.iter().flat_map(|tab| &tab.panes).collect();
            let working: Vec<_> = panes
                .iter()
                .filter_map(|pane| pane.agent.as_ref().filter(|agent| agent.status == ChatStatus::Working))
                .map(|agent| agent.name.as_deref())
                .collect();
            (workspace.id.as_str(), workspace.tabs.len(), panes.len(), working)
        })
        .collect();
    assert_eq!(ends, [("w1", 2, 3, vec![Some("Claude Code")]), ("w2", 1, 1, vec![])]);
}

async fn a_workspace_that_was_not_changed_says_why(way: Way) {
    let host = RelayHost::start(herdr_with_workspaces().await).await;
    let connection = host.connect(way).await;

    for name in ["", "  ", "a\nb", &"長".repeat(201)] {
        assert_eq!(
            within(connection.rename_workspace(&workspace("w1"), name)).await,
            Err(Error::InvalidName),
            "{name:?}"
        );
    }
    assert_eq!(changes(&host.herdr), (0, 0));

    host.herdr.reply_once("workspace.rename", recorded("error.workspace-rename-not-found.ndjson"));
    assert_eq!(within(connection.rename_workspace(&workspace("w9"), "帳本")).await, Err(Error::WorkspaceGone));
    host.herdr.reply_once("workspace.close", recorded("error.workspace-close-not-found.ndjson"));
    assert_eq!(within(connection.close_workspace(&workspace("w9"))).await, Err(Error::WorkspaceGone.into()));

    let before = changes(&host.herdr);
    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.rename_workspace(&workspace("w1"), "帳本")).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.close_workspace(&workspace("w1"))).await, Err(Error::ReadOnly.into()));
    assert_eq!(changes(&host.herdr), before);
}

/// 每個 Workspace 的 repo 與是不是 worktree;沒有的不在 Git 專案裡。
pub(crate) fn checkouts(workspaces: &[(&str, Option<(&str, bool)>)]) -> Value {
    let mut listed = snapshot(&workspaces.iter().map(|(id, _)| (*id, &[][..])).collect::<Vec<_>>());
    for (index, (_, checkout)) in workspaces.iter().enumerate() {
        if let Some((repo, is_linked)) = checkout {
            listed["result"]["snapshot"]["workspaces"][index]["worktree"] =
                json!({"repo_key": repo, "repo_name": "ledger", "repo_root": "/demo", "checkout_path": "/demo", "is_linked_worktree": is_linked});
        }
    }
    listed
}

async fn closing_a_workspace_says_which_worktrees_are_still_open(way: Way) {
    let host = RelayHost::start(herdr_with_workspaces().await).await;
    let connection = host.connect(way).await;
    let refused = recorded("error.workspace-close-group-required.ndjson");
    host.herdr.set_reply("workspace.close", refused);
    let closing = async |listed: Value| {
        host.herdr.set_reply("session.snapshot", listed);
        let error = within(connection.close_workspace(&workspace("w1"))).await.unwrap_err();
        assert_eq!(error.reason, Error::WorktreesOpen);
        let open = error.open_worktrees?;
        Some(open.into_iter().map(|open| (open.workspace.as_str().to_owned(), open.name)).collect::<Vec<_>>())
    };
    let named = |id: &str| (id.to_owned(), format!("{id} name"));

    let (main, linked, elsewhere) = (Some(("a", false)), Some(("a", true)), Some(("b", true)));
    let listed = checkouts(&[("w1", main), ("w2", linked), ("w3", None), ("w4", elsewhere), ("w5", linked)]);
    assert_eq!(closing(listed.clone()).await, Some(vec![named("w2"), named("w5")]));

    let mut without_name = listed.clone();
    without_name["result"]["snapshot"]["workspaces"][1]["label"] = Value::Null;
    let mut without_kind = listed.clone();
    without_kind["result"]["snapshot"]["workspaces"][1]["worktree"]["is_linked_worktree"] = Value::Null;
    let mut without_id = listed.clone();
    without_id["result"]["snapshot"]["workspaces"][1]["workspace_id"] = Value::Null;
    let mut without_repo = listed.clone();
    without_repo["result"]["snapshot"]["workspaces"][3]["worktree"]["repo_key"] = Value::Null;
    for (unknown, why) in [
        (checkouts(&[("w1", None), ("w2", None)]), "herdr 沒有說"),
        (checkouts(&[("w1", main), ("w3", None)]), "已經都關掉了"),
        (checkouts(&[("w2", linked)]), "這個 Workspace 已經不在"),
        (
            checkouts(&[("w1", main), ("w2", linked), ("w3", main)]),
            "另一個主要的 checkout 也開著,herdr 0.9.4 起不會擋",
        ),
        (without_name, "少了名稱"),
        (without_kind, "不知道是不是 worktree"),
        (without_id, "少了編號"),
        (without_repo, "不知道是不是同一個 repo"),
        (json!({"id": "", "error": {"code": "internal", "message": "x"}}), "讀不到"),
    ] {
        assert_eq!(closing(unknown).await, None, "{why}");
    }
}

pub(crate) fn herdr_version(version: &str) -> Value {
    let mut pong = recorded("ping.ndjson");
    pong["result"]["version"] = json!(version);
    pong
}

async fn a_herdr_that_would_close_the_worktrees_too_is_not_asked_to(way: Way) {
    let host = RelayHost::start(herdr_with_workspaces().await).await;
    let connection = host.connect(way).await;
    let (main, linked, elsewhere) = (Some(("a", false)), Some(("a", true)), Some(("b", true)));
    let listed = checkouts(&[("w1", main), ("w2", linked), ("w3", None), ("w4", elsewhere), ("w5", linked)]);
    host.herdr.set_reply("session.snapshot", listed.clone());

    for version in ["0.7.2", "0.8.2", "0.9.0-preview.1", "unknown"] {
        host.herdr.set_reply("ping", herdr_version(version));
        let error = within(connection.close_workspace(&workspace("w1"))).await.unwrap_err();
        assert_eq!(error.reason, Error::WorktreesOpen, "{version}");
        let open: Vec<_> = error.open_worktrees.unwrap().into_iter().map(|open| open.name).collect();
        assert_eq!(open, ["w2 name", "w5 name"]);
    }
    host.herdr.set_reply("ping", herdr_version("0.8.2"));
    assert_eq!(within(connection.close_workspace(&workspace("w9"))).await, Err(Error::WorkspaceGone.into()));

    host.herdr
        .set_reply("session.snapshot", checkouts(&[("w1", main), ("w2", linked), ("w3", main)]));
    let error = within(connection.close_workspace(&workspace("w1"))).await.unwrap_err();
    let expected = (Error::WorktreesOpen, None);
    assert_eq!(
        (error.reason, error.open_worktrees),
        expected,
        "另一個主要的 checkout 也會被關,但它不是 worktree"
    );

    let mut without_repo = listed.clone();
    without_repo["result"]["snapshot"]["workspaces"][1]["worktree"]["repo_key"] = Value::Null;
    let mut without_kind = listed.clone();
    without_kind["result"]["snapshot"]["workspaces"][0]["worktree"]["is_linked_worktree"] = Value::Null;
    for unknown in [without_repo, without_kind, json!({"id": ""})] {
        host.herdr.set_reply("session.snapshot", unknown);
        let error = within(connection.close_workspace(&workspace("w1"))).await.unwrap_err();
        assert_eq!((error.reason, error.open_worktrees), (Error::HerdrFailed, None), "說不準就不關");
    }
    assert_eq!(host.herdr.count("workspace.close"), 0);

    host.herdr.set_reply("session.snapshot", listed);
    for alone in ["w2", "w3"] {
        assert_eq!(within(connection.close_workspace(&workspace(alone))).await, Ok(()), "只關它自己");
    }
    for version in ["0.9.0", "0.9.5-preview.2", "0.10.1", "1.0.0"] {
        host.herdr.set_reply("ping", herdr_version(version));
        assert_eq!(within(connection.close_workspace(&workspace("w1"))).await, Ok(()), "{version} 自己會擋");
    }
    assert_eq!(host.herdr.count("workspace.close"), 6);
}

async fn a_workspace_change_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_with_workspaces().await).await;
    let connection = Arc::new(host.connect(way).await);
    host.herdr.reply_once("workspace.rename", json!({"id": ""}));
    assert_eq!(within(connection.rename_workspace(&workspace("w1"), "帳本")).await, Err(Error::OutcomeUnknown));

    let _gate = host.herdr.hold_next("workspace.close");
    let closing = tokio::spawn({
        let connection = connection.clone();
        async move { connection.close_workspace(&workspace("w1")).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("workspace.close") == 1).await;
    let host = host.restart().await;

    assert_eq!(within(closing).await.unwrap(), Err(Error::OutcomeUnknown.into()));
    assert_eq!(within(connection.workspaces()).await.unwrap().len(), 2, "可以重新讀取列表");
    assert_eq!(changes(&host.herdr), (1, 1));
}

/// 一個 Tab 有兩個 Agent 與兩個終端機,只有一個終端機設了標題。
fn shared_tab(title: &str) -> Value {
    let places = [
        ("w1:t1", "w1:p1", Some("idle")),
        ("w1:t1", "w1:p2", Some("idle")),
        ("w1:t1", "w1:p3", None),
        ("w1:t1", "w1:p4", None),
    ];
    let mut listed = snapshot(&[("w1", &places)]);
    let snapshot = &mut listed["result"]["snapshot"];
    for agent in ["agents", "panes"] {
        for pane in snapshot[agent].as_array_mut().unwrap() {
            pane["cwd"] = json!("/Users/demo/Projects/ledger");
            if pane["agent"].is_string() {
                let session = format!("session-{}", pane["pane_id"].as_str().unwrap().replace(':', "-"));
                pane["agent_session"] = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": session});
            }
        }
    }
    snapshot["panes"][2]["terminal_title"] = json!(format!("⠋ {title}"));
    snapshot["panes"][2]["terminal_title_stripped"] = json!(title);
    listed
}

/// 直到第一個 Tab 變成這樣。
async fn tab_becomes(updates: &mut WorkspaceUpdates, expected: impl Fn(&Tab) -> bool) {
    within(async {
        loop {
            if expected(&updates.next().await.expect("還連著").unwrap()[0].tabs[0]) {
                return;
            }
        }
    })
    .await;
}

fn titles(tab: &Tab) -> Vec<Option<&str>> {
    tab.panes.iter().map(|pane| pane.title.as_deref()).collect()
}

fn said(tab: &Tab) -> Vec<Option<&str>> {
    let agents = tab.panes.iter().filter_map(|pane| pane.agent.as_ref());
    agents.map(|agent| agent.last_message.as_ref().map(|message| message.text.as_str())).collect()
}

async fn what_every_pane_in_a_tab_is_doing_is_known(way: Way) {
    let home = Home::new();
    home.write_for("w1:p1", &user("u1", "整理一下"));
    home.write_for("w1:p2", &user("u2", &"長".repeat(500)));
    let herdr = herdr_with(shared_tab("make test")).await;
    herdr.set_reply("events.subscribe", recorded("events.subscribe.started.ndjson"));
    let host = RelayHost::start_with(herdr, home.configure()).await;
    let connection = host.connect_read_only(way).await;
    let mut updates = connection.watch_workspaces();

    let cut = format!("{}…", "長".repeat(200));
    tab_becomes(&mut updates, |tab| {
        titles(tab) == [None, None, Some("make test"), None] && said(tab) == [Some("整理一下"), Some(cut.as_str())]
    })
    .await;

    let subscribed = |herdr: &FakeHerdr| herdr.last_subscription().iter().any(|(event, _)| event == "pane.updated");
    host.herdr.wait_until(subscribed).await;
    host.herdr.set_reply("session.snapshot", shared_tab("vim"));
    host.herdr.push_event(json!({"event": "pane_updated", "data": {"pane": {"pane_id": "w1:p3"}}}));
    tab_becomes(&mut updates, |tab| titles(tab) == [None, None, Some("vim"), None]).await;
    assert_eq!(host.herdr.count("pane.read"), 0, "不讀終端機畫面");
}

crate::each_way! {
    what_every_pane_in_a_tab_is_doing_is_known
    a_workspace_is_renamed_and_closed
    what_closing_a_workspace_ends_is_known_beforehand
    a_workspace_that_was_not_changed_says_why
    closing_a_workspace_says_which_worktrees_are_still_open
    a_herdr_that_would_close_the_worktrees_too_is_not_asked_to
    a_workspace_change_whose_outcome_is_unknown_is_not_repeated
}

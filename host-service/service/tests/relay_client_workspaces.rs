//! 以 client 替 Workspace 改名與關閉 Workspace。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use std::sync::Arc;

use purrdr_relay_client::{ChatStatus, Error, WorkspaceId};
use serde_json::json;
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{herdr_with, sent, snapshot};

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
    assert_eq!(within(connection.close_workspace(&workspace("w9"))).await, Err(Error::WorkspaceGone));
    host.herdr
        .reply_once("workspace.close", recorded("error.workspace-close-group-required.ndjson"));
    assert_eq!(within(connection.close_workspace(&workspace("w1"))).await, Err(Error::WorktreesOpen));

    let before = changes(&host.herdr);
    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.rename_workspace(&workspace("w1"), "帳本")).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.close_workspace(&workspace("w1"))).await, Err(Error::ReadOnly));
    assert_eq!(changes(&host.herdr), before);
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

    assert_eq!(within(closing).await.unwrap(), Err(Error::OutcomeUnknown));
    assert_eq!(within(connection.workspaces()).await.unwrap().len(), 2, "可以重新讀取列表");
    assert_eq!(changes(&host.herdr), (1, 1));
}

crate::each_way! {
    a_workspace_is_renamed_and_closed
    what_closing_a_workspace_ends_is_known_beforehand
    a_workspace_that_was_not_changed_says_why
    a_workspace_change_whose_outcome_is_unknown_is_not_repeated
}

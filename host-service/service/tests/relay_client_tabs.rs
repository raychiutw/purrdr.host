//! 以 client 替 Tab 改名與關閉 Tab。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use std::sync::Arc;

use purrdr_relay_client::{ChatStatus, Connection, Error, TabId};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{herdr_with, refusal, sent, snapshot};

async fn herdr_with_tabs() -> FakeHerdr {
    let first = &[("w1:t1", "w1:p1", Some("working")), ("w1:t1", "w1:p2", None), ("w1:t2", "w1:p3", Some("idle"))];
    let herdr = herdr_with(snapshot(&[("w1", first), ("w2", &[("w2:t1", "w2:p1", None)])])).await;
    herdr.set_reply("tab.rename", recorded("tab.rename.ndjson"));
    herdr.set_reply("tab.close", recorded("tab.close.ndjson"));
    herdr
}

fn tab(id: &str) -> TabId {
    TabId::from(id.to_owned())
}

fn changes(herdr: &FakeHerdr) -> (usize, usize) {
    (herdr.count("tab.rename"), herdr.count("tab.close"))
}

async fn a_tab_is_renamed_and_closed(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;

    assert_eq!(within(connection.rename_tab(&tab("w1:t1"), "帳本")).await, Ok(()));
    assert_eq!(within(connection.close_tab(&tab("w1:t2"))).await, Ok(()));

    assert_eq!(sent(&host.herdr, "tab.rename"), [json!({"tab_id": "w1:t1", "label": "帳本"})]);
    assert_eq!(sent(&host.herdr, "tab.close"), [json!({"tab_id": "w1:t2"})]);
}

async fn what_closing_a_tab_ends_is_known_beforehand(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect_read_only(way).await;

    let workspaces = within(connection.workspaces()).await.unwrap();

    let ends: Vec<_> = workspaces
        .iter()
        .flat_map(|workspace| {
            workspace.tabs.iter().map(|tab| {
                let working = tab
                    .panes
                    .iter()
                    .any(|pane| pane.agent.as_ref().is_some_and(|agent| agent.status == ChatStatus::Working));
                (tab.id.as_str(), tab.panes.len(), working, workspace.tabs.len() == 1)
            })
        })
        .collect();
    assert_eq!(ends, [("w1:t1", 2, true, false), ("w1:t2", 1, false, false), ("w2:t1", 1, false, true)]);
}

async fn a_tab_that_was_not_changed_says_why(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;

    for name in ["", "  ", "a\nb", &"長".repeat(201)] {
        assert_eq!(within(connection.rename_tab(&tab("w1:t1"), name)).await, Err(Error::InvalidName), "{name:?}");
    }
    assert_eq!(changes(&host.herdr), (0, 0));

    host.herdr.reply_once("tab.rename", recorded("error.tab-rename-not-found.ndjson"));
    assert_eq!(within(connection.rename_tab(&tab("w1:t9"), "帳本")).await, Err(Error::TabGone));
    host.herdr.reply_once("tab.close", recorded("error.tab-close-not-found.ndjson"));
    assert_eq!(within(connection.close_tab(&tab("w1:t9"))).await, Err(Error::TabGone));
    host.herdr.reply_once("tab.close", refusal("workspace_group_close_required"));
    assert_eq!(within(connection.close_tab(&tab("w1:t1"))).await, Err(Error::WorktreesOpen));

    let before = changes(&host.herdr);
    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.rename_tab(&tab("w1:t1"), "帳本")).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.close_tab(&tab("w1:t1"))).await, Err(Error::ReadOnly));
    assert_eq!(changes(&host.herdr), before);
}

async fn a_change_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = Arc::new(host.connect(way).await);
    let unanswered = || -> Value { json!({"id": ""}) };
    host.herdr.reply_once("tab.rename", unanswered());
    assert_eq!(within(connection.rename_tab(&tab("w1:t1"), "帳本")).await, Err(Error::OutcomeUnknown));
    host.herdr.reply_once("tab.close", unanswered());
    assert_eq!(within(connection.close_tab(&tab("w1:t1"))).await, Err(Error::OutcomeUnknown));

    let _gate = host.herdr.hold_next("tab.close");
    let closing = tokio::spawn({
        let connection: Arc<Connection> = connection.clone();
        async move { connection.close_tab(&tab("w1:t1")).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("tab.close") == 2).await;
    let host = host.restart().await;

    assert_eq!(within(closing).await.unwrap(), Err(Error::OutcomeUnknown));
    assert_eq!(within(connection.workspaces()).await.unwrap().len(), 2, "可以重新讀取列表");
    assert_eq!(changes(&host.herdr), (1, 2));
}

crate::each_way! {
    a_tab_is_renamed_and_closed
    what_closing_a_tab_ends_is_known_beforehand
    a_tab_that_was_not_changed_says_why
    a_change_whose_outcome_is_unknown_is_not_repeated
}

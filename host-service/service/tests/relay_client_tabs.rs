//! 以 client 替 Tab 改名與關閉 Tab。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use std::sync::Arc;

use purrdr_relay_client::{ChatStatus, Connection, Error, TabId};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{herdr_with, refusal, sent, snapshot};
use crate::relay_client_workspaces::{checkouts, herdr_version};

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
    assert_eq!(within(connection.close_tab(&tab("w1:t1"))).await, Err(Error::TabGone.into()), "確認之後才不見");
    let asked = host.herdr.count("tab.close");
    assert_eq!(within(connection.close_tab(&tab("w1:t9"))).await, Err(Error::TabGone.into()));
    assert_eq!(host.herdr.count("tab.close"), asked);

    let before = changes(&host.herdr);
    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.rename_tab(&tab("w1:t1"), "帳本")).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.close_tab(&tab("w1:t1"))).await, Err(Error::ReadOnly.into()));
    assert_eq!(changes(&host.herdr), before);
}

/// `w1` 是主要的 checkout、只有一個 Tab;同一個 repo 的 worktree 開在 `w2` 與 `w5`,都不只一個 Tab。
fn last_tab_beside_worktrees() -> Value {
    let (main, linked, elsewhere) = (Some(("a", false)), Some(("a", true)), Some(("b", true)));
    let listed = checkouts(&[("w1", main), ("w2", linked), ("w3", None), ("w4", elsewhere), ("w5", linked)]);
    with_tabs(listed, &["w1:t1", "w2:t1", "w2:t2", "w3:t1", "w4:t1", "w5:t1", "w5:t2"])
}

fn with_tabs(mut listed: Value, tabs: &[&str]) -> Value {
    let tabs = tabs
        .iter()
        .map(|tab| json!({"tab_id": tab, "workspace_id": tab.split(':').next(), "label": tab}));
    listed["result"]["snapshot"]["tabs"] = tabs.collect();
    listed
}

/// 沒有關掉的原因,與主機說的還開著的 worktree。
async fn why_not_closed(connection: &Connection, closing: &str) -> (Error, Option<Vec<String>>) {
    let error = within(connection.close_tab(&tab(closing))).await.unwrap_err();
    let open = error.open_worktrees.map(|open| open.into_iter().map(|open| open.name).collect());
    (error.reason, open)
}

async fn closing_the_last_tab_does_not_close_the_other_worktrees(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;
    let named = Some(vec!["w2 name".to_owned(), "w5 name".to_owned()]);

    host.herdr.set_reply("session.snapshot", last_tab_beside_worktrees());
    for version in ["0.7.5-preview.1", "0.8.0", "0.8.2", "0.9.0", "0.9.5", "unknown"] {
        host.herdr.set_reply("ping", herdr_version(version));
        assert_eq!(why_not_closed(&connection, "w1:t1").await, (Error::WorktreesOpen, named.clone()), "{version}");
    }
    assert_eq!(host.herdr.count("tab.close"), 0, "不問就會一起關掉");

    for alone in ["w3:t1", "w4:t1", "w5:t1"] {
        assert_eq!(within(connection.close_tab(&tab(alone))).await, Ok(()), "{alone}");
    }
    let (main, linked) = (Some(("a", false)), Some(("a", true)));
    let two_tabs = with_tabs(checkouts(&[("w1", main), ("w2", linked)]), &["w1:t1", "w1:t2", "w2:t1"]);
    host.herdr.set_reply("session.snapshot", two_tabs);
    assert_eq!(within(connection.close_tab(&tab("w1:t1"))).await, Ok(()), "不是最後一個");
    assert_eq!(within(connection.close_tab(&tab("w2:t1"))).await, Ok(()), "worktree 只關它自己");
    assert_eq!(host.herdr.count("tab.close"), 5);
}

async fn a_herdr_that_keeps_the_last_tab_is_asked_and_refuses(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;
    host.herdr.set_reply("session.snapshot", last_tab_beside_worktrees());
    host.herdr.set_reply("tab.close", refusal("tab_close_failed"));
    for version in ["0.7.2", "0.7.5"] {
        host.herdr.set_reply("ping", herdr_version(version));
        assert_eq!(
            why_not_closed(&connection, "w1:t1").await,
            (Error::HerdrRefused, None),
            "關掉 worktree 也沒有用"
        );
    }
    assert_eq!(host.herdr.count("tab.close"), 2);
}

async fn the_last_tab_beside_another_main_checkout_follows_the_herdr_version(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;
    let (main, linked) = (Some(("a", false)), Some(("a", true)));
    let listed = with_tabs(checkouts(&[("w1", main), ("w2", linked), ("w3", main)]), &["w1:t1", "w2:t1", "w3:t1"]);
    host.herdr.set_reply("session.snapshot", listed);

    for version in ["0.8.2", "0.9.3", "0.9.4-preview.1", "unknown"] {
        host.herdr.set_reply("ping", herdr_version(version));
        assert_eq!(why_not_closed(&connection, "w1:t1").await, (Error::WorktreesOpen, None), "{version}");
    }
    assert_eq!(host.herdr.count("tab.close"), 0);
    for version in ["0.9.4", "0.9.5", "0.10.0"] {
        host.herdr.set_reply("ping", herdr_version(version));
        assert_eq!(within(connection.close_tab(&tab("w1:t1"))).await, Ok(()), "{version} 只關它自己");
    }
}

async fn a_last_tab_is_not_closed_when_the_other_worktrees_are_unknown(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;
    let changed = |pointer: &str| {
        let mut listed = last_tab_beside_worktrees();
        *listed["result"]["snapshot"].pointer_mut(pointer).unwrap() = Value::Null;
        listed
    };
    for unknown in [
        changed("/workspaces/0/worktree/is_linked_worktree"),
        changed("/workspaces/1/worktree/repo_key"),
        changed("/tabs/0/workspace_id"),
        json!({"id": ""}),
    ] {
        host.herdr.set_reply("session.snapshot", unknown);
        assert_eq!(why_not_closed(&connection, "w1:t1").await, (Error::HerdrFailed, None));
    }
    assert_eq!(host.herdr.count("tab.close"), 0);
}

async fn a_last_tab_herdr_asks_to_confirm_says_which_worktrees_are_open(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = host.connect(way).await;
    let alone = with_tabs(checkouts(&[("w1", Some(("a", false)))]), &["w1:t1"]);
    host.herdr.set_reply("session.snapshot", alone);
    host.herdr.set_reply("tab.close", refusal("confirmation_required"));
    assert_eq!(why_not_closed(&connection, "w1:t1").await, (Error::WorktreesOpen, None), "又都關掉了");

    let gate = host.herdr.hold_next("tab.close");
    let closing = why_not_closed(&connection, "w1:t1");
    let opened = async {
        host.herdr.wait_until(|herdr| herdr.count("tab.close") == 2).await;
        host.herdr.set_reply("session.snapshot", last_tab_beside_worktrees());
        drop(gate);
    };
    let (answer, ()) = tokio::join!(closing, opened);

    let named = Some(vec!["w2 name".to_owned(), "w5 name".to_owned()]);
    assert_eq!(answer, (Error::WorktreesOpen, named), "確認之後才開的");
}

async fn a_change_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_with_tabs().await).await;
    let connection = Arc::new(host.connect(way).await);
    let unanswered = || -> Value { json!({"id": ""}) };
    host.herdr.reply_once("tab.rename", unanswered());
    assert_eq!(within(connection.rename_tab(&tab("w1:t1"), "帳本")).await, Err(Error::OutcomeUnknown));
    host.herdr.reply_once("tab.close", unanswered());
    assert_eq!(within(connection.close_tab(&tab("w1:t1"))).await, Err(Error::OutcomeUnknown.into()));

    let _gate = host.herdr.hold_next("tab.close");
    let closing = tokio::spawn({
        let connection: Arc<Connection> = connection.clone();
        async move { connection.close_tab(&tab("w1:t1")).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("tab.close") == 2).await;
    let host = host.restart().await;

    assert_eq!(within(closing).await.unwrap(), Err(Error::OutcomeUnknown.into()));
    assert_eq!(within(connection.workspaces()).await.unwrap().len(), 2, "可以重新讀取列表");
    assert_eq!(changes(&host.herdr), (1, 2));
}

crate::each_way! {
    a_tab_is_renamed_and_closed
    what_closing_a_tab_ends_is_known_beforehand
    a_tab_that_was_not_changed_says_why
    closing_the_last_tab_does_not_close_the_other_worktrees
    a_herdr_that_keeps_the_last_tab_is_asked_and_refuses
    the_last_tab_beside_another_main_checkout_follows_the_herdr_version
    a_last_tab_is_not_closed_when_the_other_worktrees_are_unknown
    a_last_tab_herdr_asks_to_confirm_says_which_worktrees_are_open
    a_change_whose_outcome_is_unknown_is_not_repeated
}

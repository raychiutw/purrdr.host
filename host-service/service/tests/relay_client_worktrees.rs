//! 以 client 新增 worktree,並事先判斷 Workspace 是不是 Git 專案。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use std::path::Path;
use std::sync::Arc;

use purrdr_relay_client::{AgentKind, AgentLaunch, Connection, Discarded, Error, GitProject, NewTab, WorktreeError};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{existing, herdr_for_launching, herdr_with, ready_agent, refusal, sent, snapshot};

const BRANCH: &str = "feature/sketch";

async fn herdr_for_worktrees() -> FakeHerdr {
    let herdr = herdr_for_launching().await;
    herdr.set_reply("worktree.create", recorded("worktree.create.ndjson"));
    herdr
}

async fn new_worktree(connection: &Connection) -> Result<NewTab, WorktreeError> {
    within(connection.create_worktree(&existing(), BRANCH)).await
}

async fn a_worktree_is_created_and_takes_a_new_chat(way: Way) {
    let host = RelayHost::start(herdr_for_worktrees().await).await;
    let connection = host.connect(way).await;

    let tab = new_worktree(&connection).await.unwrap();

    assert_eq!((tab.workspace().as_str(), tab.pane().as_str()), ("w3", "w3:p1"));
    assert_eq!(
        sent(&host.herdr, "worktree.create"),
        [json!({"workspace_id": "w1", "branch": BRANCH, "focus": false})]
    );
    let launch = AgentLaunch::new(&tab, &AgentKind::from("claude".to_owned())).unwrap();
    assert_eq!(ready_agent(&connection, &launch).await.pane(), tab.pane());
}

async fn an_unused_worktree_workspace_can_be_closed_again(way: Way) {
    let host = RelayHost::start(herdr_for_worktrees().await).await;
    let connection = host.connect(way).await;
    let tab = new_worktree(&connection).await.unwrap();
    let opened = snapshot(&[("w1", &[("w1:t1", "w1:p1", None)]), ("w3", &[("w3:t1", "w3:p1", None)])]);
    host.herdr.set_reply("session.snapshot", opened);
    host.herdr.set_reply("workspace.close", recorded("workspace.close.ndjson"));

    assert_eq!(within(connection.discard(&tab)).await, Ok(Discarded::Closed));
    assert_eq!(sent(&host.herdr, "workspace.close"), [json!({"workspace_id": "w3"})]);
}

async fn a_worktree_that_was_not_created_says_why(way: Way) {
    let host = RelayHost::start(herdr_for_worktrees().await).await;
    let connection = host.connect(way).await;

    let long = "長".repeat(100);
    for branch in ["", "-b", "a b", "a/../b", "a\n", "a~1", "a:b", "a\\b", &long] {
        let refused = within(connection.create_worktree(&existing(), branch)).await.unwrap_err();
        assert_eq!((refused.reason, refused.detail), (Error::InvalidBranch, None), "{branch:?}");
    }
    assert_eq!(host.herdr.count("worktree.create"), 0);

    let git = "Preparing worktree (checking out 'feature/sketch')\nfatal: '/home/demo/.herdr/worktrees/garden-journal/feature-sketch' already exists";
    for (reply, reason, detail) in [
        (recorded("error.not-git-worktree.ndjson"), Error::NotGitProject, None),
        (recorded("error.worktree-create-not-found.ndjson"), Error::WorkspaceGone, None),
        (recorded("error.worktree-create-again.ndjson"), Error::WorktreeRefused, Some(git)),
        (
            json!({"id": "", "error": {"code": "worktree_create_failed", "message": "致命錯誤:\u{1b}[31m 已經存在\u{202e}\r\n\n"}}),
            Error::WorktreeRefused,
            Some("致命錯誤:[31m 已經存在"),
        ),
        (
            json!({"id": "", "error": {"code": "worktree_create_failed", "message": "program not found"}}),
            Error::GitNotInstalled,
            None,
        ),
        (refusal("something_new"), Error::HerdrRefused, None),
    ] {
        host.herdr.reply_once("worktree.create", reply);
        let refused = new_worktree(&connection).await.unwrap_err();
        assert_eq!((refused.reason, refused.detail.as_deref()), (reason, detail));
    }

    let before = host.herdr.count("worktree.create");
    let watcher = host.connect_read_only(way).await;
    assert_eq!(new_worktree(&watcher).await.unwrap_err().reason, Error::ReadOnly);
    assert_eq!(host.herdr.count("worktree.create"), before);
}

async fn a_worktree_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr_for_worktrees().await).await;
    let connection = Arc::new(host.connect(way).await);
    for reply in [json!({"id": "", "result": {"type": "worktree_created"}}), json!({"id": ""})] {
        host.herdr.reply_once("worktree.create", reply);
        assert_eq!(new_worktree(&connection).await.unwrap_err().reason, Error::OutcomeUnknown);
    }

    let _gate = host.herdr.hold_next("worktree.create");
    let creating = tokio::spawn({
        let connection = connection.clone();
        async move { connection.create_worktree(&existing(), BRANCH).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("worktree.create") == 3).await;
    let host = host.restart().await;

    assert_eq!(within(creating).await.unwrap().unwrap_err().reason, Error::OutcomeUnknown);
    within(connection.workspaces()).await.unwrap();
    assert_eq!(host.herdr.count("worktree.create"), 3);
}

/// 一個 Workspace `w1`;每個 Pane 是資料夾與有沒有 Agent。
fn panes_in(folders: &[(&Path, bool)]) -> Value {
    let names: Vec<String> = (1..=folders.len()).map(|number| format!("w1:p{number}")).collect();
    let places: Vec<_> = names
        .iter()
        .zip(folders)
        .map(|(name, (_, agent))| ("w1:t1", name.as_str(), agent.then_some("idle")))
        .collect();
    let mut snapshot = snapshot(&[("w1", &places)]);
    for kind in ["panes", "agents"] {
        for pane in snapshot["result"]["snapshot"][kind].as_array_mut().unwrap() {
            let number = names.iter().position(|name| pane["pane_id"] == *name).unwrap();
            pane["cwd"] = json!(folders[number].0);
        }
    }
    snapshot
}

async fn a_git_project_is_recognised_only_when_the_host_can_tell(way: Way) {
    let (project, plain) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    gix::init(project.path()).unwrap();
    let (project, plain) = (project.path(), plain.path());
    let host = RelayHost::start(herdr_with(snapshot(&[])).await).await;
    let connection = host.connect_read_only(way).await;

    for (panes, expected) in [
        (&[(project, true)] as &[_], GitProject::Yes),
        (&[(plain, true)], GitProject::No),
        (&[(plain, true), (plain, false)], GitProject::No),
        (&[(project, false)], GitProject::Unknown),
        (&[(plain, true), (project, false)], GitProject::Unknown),
        (&[(plain, true), (project, true)], GitProject::Unknown),
    ] {
        host.herdr.set_reply("session.snapshot", panes_in(panes));
        let workspaces = within(connection.workspaces()).await.unwrap();
        assert_eq!(within(connection.git_project(&workspaces[0])).await, Ok(expected), "{panes:?}");
    }
}

crate::each_way! {
    a_worktree_is_created_and_takes_a_new_chat
    an_unused_worktree_workspace_can_be_closed_again
    a_worktree_that_was_not_created_says_why
    a_worktree_whose_outcome_is_unknown_is_not_repeated
    a_git_project_is_recognised_only_when_the_host_can_tell
}

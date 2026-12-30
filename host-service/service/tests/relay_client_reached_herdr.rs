//! 主機說得出請求有沒有送到 herdr:確定沒有時 client 說原因,可能送到了才是結果不明。對面是行程內真的主機服務,herdr 是假的。

use crate::support;

use purrdr_relay_client::{AgentKind, AgentLaunch, Chat, Connection, Error, NewTab, OutgoingMessage, ReadyAgent, TabId};
use serde_json::json;
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

use crate::relay_client_new_chat::{created_tab, created_workspace, existing, new_tab, ready_agent};
use crate::relay_client_operations::herdr_for_stopping;

/// 每一種改變送到 herdr 的 method。
const CHANGES: [&str; 10] = [
    "workspace.create",
    "tab.create",
    "tab.rename",
    "tab.close",
    "workspace.rename",
    "workspace.close",
    "worktree.create",
    "agent.start",
    "agent.prompt",
    "pane.send_keys",
];

/// `w1:p1` 的 Claude 正在工作,其他的都做得到。
async fn herdr() -> FakeHerdr {
    let herdr = herdr_for_stopping("claude", &["main-running", "background-stopped"]).await;
    herdr.set_reply("workspace.create", created_workspace());
    herdr.set_reply("worktree.create", recorded("worktree.create.ndjson"));
    herdr.set_reply("tab.create", created_tab());
    herdr.set_reply("tab.rename", json!({"id": "", "result": {"type": "ok"}}));
    herdr.set_reply("tab.close", json!({"id": "", "result": {"type": "ok"}}));
    herdr.set_reply("workspace.rename", json!({"id": "", "result": {"type": "ok"}}));
    herdr.set_reply("workspace.close", json!({"id": "", "result": {"type": "ok"}}));
    herdr.set_reply("agent.start", recorded("agent.start.ndjson"));
    herdr.set_reply("agent.get", recorded("agent.get.ready.ndjson"));
    let mut prompted = recorded("agent.prompt.ndjson");
    prompted["result"]["delivery"] = json!("written_to_pty");
    herdr.set_reply("agent.prompt", prompted);
    herdr.set_reply("agent.wait", recorded("agent.wait.matched.ndjson"));
    herdr
}

/// 要改變的東西,在 herdr 停止之前準備好。
struct Prepared {
    chat: Chat,
    launch: AgentLaunch,
    first: OutgoingMessage,
    message: OutgoingMessage,
}

fn launch(tab: &NewTab) -> AgentLaunch {
    AgentLaunch::new(tab, &AgentKind::from("claude".to_owned())).unwrap()
}

impl Prepared {
    async fn on(connection: &Connection) -> Prepared {
        let chat = within(connection.chats()).await.unwrap().remove(0);
        let agent: ReadyAgent = ready_agent(connection, &launch(&new_tab(connection).await)).await;
        Prepared {
            launch: launch(&new_tab(connection).await),
            first: OutgoingMessage::first(&agent, "整理一下").unwrap(),
            message: OutgoingMessage::to(&chat, "下一步").unwrap(),
            chat,
        }
    }

    /// 每一種改變各做一次的結果。
    async fn change_everything(&self, connection: &Connection) -> Vec<(&'static str, Option<Error>)> {
        let tab = TabId::from("w1:p1-tab".to_owned());
        let folder = tempfile::tempdir().unwrap();
        vec![
            (
                "workspace.create",
                within(connection.create_workspace(folder.path().to_str().unwrap(), None)).await.err(),
            ),
            ("tab.create", within(connection.create_tab(&existing(), None)).await.err()),
            ("tab.rename", within(connection.rename_tab(&tab, "帳本")).await.err()),
            ("tab.close", within(connection.close_tab(&tab)).await.err().map(|error| error.reason)),
            ("workspace.rename", within(connection.rename_workspace(&existing(), "帳本")).await.err()),
            (
                "workspace.close",
                within(connection.close_workspace(&existing())).await.err().map(|error| error.reason),
            ),
            (
                "worktree.create",
                within(connection.create_worktree(&existing(), "feature")).await.err().map(|error| error.reason),
            ),
            ("agent.start", within(connection.start_agent(&self.launch)).await.err()),
            ("agent.prompt", within(connection.send(&self.message)).await.err()),
            ("first message", within(connection.send(&self.first)).await.err()),
            ("agent.stop", within(connection.stop(&self.chat)).await.err()),
            ("ctrl+c", within(connection.force_stop(&self.chat)).await.err()),
        ]
    }
}

fn counts(herdr: &FakeHerdr) -> Vec<(&'static str, usize)> {
    CHANGES.iter().map(|method| (*method, herdr.count(method))).collect()
}

async fn a_change_herdr_may_have_received_has_an_unknown_outcome_and_is_not_repeated(way: Way) {
    let host = RelayHost::start(herdr().await).await;
    let connection = host.connect(way).await;
    let prepared = Prepared::on(&connection).await;
    let before = counts(&host.herdr);
    for method in CHANGES {
        host.herdr.drops(method);
    }

    for (change, error) in prepared.change_everything(&connection).await {
        assert_eq!(error, Some(Error::OutcomeUnknown), "{change}");
    }

    for ((method, count), (_, before)) in counts(&host.herdr).into_iter().zip(before) {
        let times = if matches!(method, "agent.prompt" | "pane.send_keys") { 2 } else { 1 };
        assert_eq!(count - before, times, "{method} 不重送");
    }
    assert_eq!(
        within(connection.send(&prepared.message)).await,
        Err(Error::OutcomeUnknown),
        "同一則再送拿到的是第一次的結果"
    );
    assert_eq!(host.herdr.count("agent.prompt"), 2);
}

crate::each_way! {
    a_change_herdr_may_have_received_has_an_unknown_outcome_and_is_not_repeated
}

#[cfg(unix)]
mod when_herdr_is_not_listening {
    use purrdr_host_service::HostServiceConfig;
    use purrdr_host_service::herdr_cli::HerdrCli;
    use purrdr_relay_client::{Delivery, Launched};

    use super::*;

    async fn a_change_that_never_reached_herdr_says_why_and_can_be_made_again(way: Way) {
        for (program, reason) in [("/usr/bin/true", Error::HerdrStopped), ("/nonexistent/herdr", Error::HerdrMissing)] {
            let host = RelayHost::start_with(herdr().await, move |config| HostServiceConfig {
                herdr_cli: HerdrCli::at_path(program.into(), Vec::new()),
                ..config
            })
            .await;
            let connection = host.connect(way).await;
            let prepared = Prepared::on(&connection).await;
            let before = counts(&host.herdr);
            host.herdr.stop_listening();

            for (change, error) in prepared.change_everything(&connection).await {
                assert_eq!(error, Some(reason), "{change}");
            }
            assert_eq!(counts(&host.herdr), before, "什麼都沒送到");

            host.herdr.listen_again();
            assert_eq!(within(connection.send(&prepared.message)).await, Ok(Delivery::Confirmed), "同一則可以再送");
            assert!(matches!(within(connection.start_agent(&prepared.launch)).await, Ok(Launched::Ready(_))));
        }
    }

    crate::each_way! {
        a_change_that_never_reached_herdr_says_why_and_can_be_made_again
    }
}

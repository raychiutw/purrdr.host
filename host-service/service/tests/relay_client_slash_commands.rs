//! 以 client 列出聊天可用的 slash 指令與 skill。對面是行程內真的主機服務,herdr 是假的,其他來源是虛構的工具。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_source::{SourceSession, Unavailable};
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{CommandSource, Delivery, Error, OutgoingMessage, SlashCommands};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::relay_client_new_chat::sent;
use crate::relay_client_operations::herdr_with;
use crate::support::memory_source::{MemorySource, session};
use crate::support::relay_host::{RelayHost, Way, within};
use crate::support::{recorded, test_files_directory};

/// 主機的家目錄與一個專案,裡面有各種 Agent 的 skill。
struct Garden {
    _root: TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Garden {
    fn new() -> Garden {
        let root = tempfile::tempdir_in(test_files_directory()).unwrap();
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let base = PathBuf::from(canonical.trim_start_matches(r"\\?\"));
        let (home, project) = (base.join("home"), base.join("garden"));
        write(&project, ".claude/commands/deploy.md", "description: 上線\nargument-hint: <env>");
        write(&home, ".claude/skills/audit/SKILL.md", "name: audit");
        write(&home, ".codex/skills/prune/SKILL.md", "name: prune\ndescription: 修枝");
        write(&project, ".agents/skills/water/SKILL.md", "name: water\ndescription: 澆水");
        Garden { _root: root, home, project }
    }

    /// herdr 回報這些 Agent,都在專案裡工作。
    fn with(&self, agents: &[&str]) -> Value {
        let agents = agents.iter().enumerate().map(|(index, agent)| {
            json!({"pane_id": format!("w1:p{index}"), "workspace_id": "w1", "tab_id": format!("w1:t{index}"), "agent": agent,
                "agent_status": "idle", "cwd": self.project.to_string_lossy()})
        });
        json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
            "workspaces": [{"workspace_id": "w1", "label": "garden"}], "agents": agents.collect::<Vec<_>>()
        }}})
    }

    fn configure(&self, source: Option<Arc<MemorySource>>) -> impl Fn(HostServiceConfig) -> HostServiceConfig + Send + Sync + 'static {
        let home = self.home.clone();
        move |config| HostServiceConfig {
            transcripts: TranscriptEnvironment {
                home: Some(home.clone()),
                ..TranscriptEnvironment::default()
            },
            agent_sources: source.iter().map(|source| source.clone() as _).collect(),
            ..config
        }
    }
}

fn write(folder: &Path, name: &str, frontmatter: &str) {
    let path = folder.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("---\n{frontmatter}\n---\n")).unwrap();
}

fn listed(commands: &SlashCommands) -> Vec<(char, &str, &CommandSource)> {
    let commands = commands.commands.iter();
    commands.map(|command| (command.prefix, command.name.as_str(), &command.source)).collect()
}

async fn each_agent_has_its_own_commands_and_some_have_no_list(way: Way) {
    let garden = Garden::new();
    let herdr = herdr_with(&[]).await;
    herdr.set_reply("session.snapshot", garden.with(&["claude", "codex", "opencode"]));
    let host = RelayHost::start_with(herdr, garden.configure(None)).await;
    let connection = host.connect_read_only(way).await;
    let chats = within(connection.chats()).await.unwrap();

    let claude = within(connection.slash_commands(&chats[0])).await.unwrap().unwrap();
    assert_eq!(
        listed(&claude),
        [('/', "deploy", &CommandSource::Project), ('/', "audit", &CommandSource::User)]
    );
    assert_eq!(
        (claude.commands[0].summary.as_deref(), claude.commands[0].argument_hint.as_deref()),
        (Some("上線"), Some("<env>"))
    );
    assert_eq!(claude.commands[1].summary, None);
    assert!(!claude.truncated && claude.disabled_plugins.is_empty());

    let codex = within(connection.slash_commands(&chats[1])).await.unwrap().unwrap();
    assert_eq!(listed(&codex), [('$', "water", &CommandSource::Project), ('$', "prune", &CommandSource::User)]);

    assert_eq!(within(connection.slash_commands(&chats[2])).await, Ok(None), "不是空的清單,也不是錯誤");

    host.herdr.set_reply("session.snapshot", garden.with(&["opencode"]));
    assert_eq!(within(connection.slash_commands(&chats[0])).await, Err(Error::ChatChanged), "換成別的 Agent");
    host.herdr.set_reply("session.snapshot", garden.with(&[]));
    assert_eq!(within(connection.slash_commands(&chats[0])).await, Err(Error::ChatChanged), "Pane 不見了");
    host.herdr.drops("session.snapshot");
    let failed = within(connection.slash_commands(&chats[1])).await.unwrap_err();
    assert_ne!(failed, Error::ChatChanged, "herdr 沒有回答不是聊天變了");
}

async fn a_chat_of_another_source_lists_the_skills_of_its_agent(way: Way) {
    let garden = Garden::new();
    let chat = |key: &str, agent: &str| SourceSession {
        agent: Some(agent.to_owned()),
        cwd: Some(garden.project.to_string_lossy().into_owned()),
        ..session(key)
    };
    let seeds = MemorySource::new("seedling", "Seedling", vec![chat("a", "codex"), chat("b", "opencode")]);
    let host = RelayHost::start_with(herdr_with(&[]).await, garden.configure(Some(seeds.clone()))).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    let chats = within(async {
        loop {
            match updates.next().await.expect("還連著") {
                Ok(listed) if listed.chats.len() == 2 => return listed.chats,
                _ => {}
            }
        }
    })
    .await;

    let codex = within(connection.other_slash_commands(&chats[0])).await.unwrap().unwrap();
    assert_eq!(listed(&codex), [('$', "water", &CommandSource::Project), ('$', "prune", &CommandSource::User)]);
    assert_eq!(within(connection.other_slash_commands(&chats[1])).await, Ok(None));

    seeds.unavailable(Unavailable::NotRunning);
    let refused = within(async {
        loop {
            if let Err(error) = connection.other_slash_commands(&chats[0]).await {
                return error;
            }
        }
    });
    assert_eq!(refused.await, Error::SourceUnavailable);
}

async fn a_command_for_the_host_is_sent_as_it_is_without_waiting_for_the_agent(way: Way) {
    let herdr = herdr_with(&[("w1:p1", "idle")]).await;
    herdr.set_reply("agent.prompt", recorded("agent.prompt.ndjson"));
    let host = RelayHost::start(herdr).await;
    let connection = host.connect(way).await;
    let chat = within(connection.chats()).await.unwrap().remove(0);

    let message = OutgoingMessage::to(&chat, "!git status").unwrap();

    assert_eq!(within(connection.send(&message)).await, Ok(Delivery::Sent));
    let sent = sent(&host.herdr, "agent.prompt");
    assert_eq!((sent.len(), &sent[0]["text"], sent[0].get("wait")), (1, &json!("!git status"), None));
}

crate::each_way! {
    each_agent_has_its_own_commands_and_some_have_no_list
    a_chat_of_another_source_lists_the_skills_of_its_agent
    a_command_for_the_host_is_sent_as_it_is_without_waiting_for_the_agent
}

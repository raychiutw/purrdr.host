//! 以 client 列出並接續舊的 session。對面是行程內真的主機服務,herdr 是假的,對話紀錄在暫存的家目錄。

use crate::support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::transcript::{TranscriptEnvironment, claude_project_folder};
use purrdr_relay_client::{AgentLaunch, Error, Launched, PastSession, PastSessions};
use serde_json::{Value, json};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};
use tempfile::TempDir;

use crate::relay_client_new_chat::{herdr_for_launching, new_tab, ready_agent, refusal, sent, snapshot};

const CLAUDE: &str = "48b84c34-58a1-465f-94b2-370ed0699957";
const CODEX: &str = "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f";
const ELSEWHERE: &str = "7c1d2e3f-0a1b-4c2d-8e3f-9a0b1c2d3e4f";

fn folder() -> &'static str {
    if cfg!(windows) { r"C:\Users\demo\ledger" } else { "/Users/demo/ledger" }
}

fn other_folder() -> &'static str {
    if cfg!(windows) { r"C:\Users\demo\garden" } else { "/Users/demo/garden" }
}

struct Home(TempDir);

impl Home {
    fn write(&self, relative: &Path, lines: &[Value], age: u64) {
        let path = self.0.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_763_690_000 - age);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
    }

    fn claude(&self, id: &str, folder: &str, age: u64) {
        let line = json!({"type": "user", "cwd": folder, "message": {"role": "user", "content": "整理\u{202e} 帳本"}});
        let path = Path::new(".claude/projects").join(claude_project_folder(folder)).join(format!("{id}.jsonl"));
        self.write(&path, &[line], age);
    }

    fn codex(&self, id: &str, folder: &str, age: u64) {
        let line = json!({"type": "session_meta", "payload": {"id": id, "cwd": folder}});
        self.write(
            &Path::new(".codex/sessions/2025/11/21").join(format!("rollout-2025-11-21T01-00-00-{id}.jsonl")),
            &[line],
            age,
        );
    }

    /// 帳本資料夾有 Claude 與較舊的 Codex,另一個資料夾有最新的 Claude。
    fn with_sessions() -> Home {
        let home = Home(tempfile::tempdir().unwrap());
        home.claude(ELSEWHERE, other_folder(), 0);
        home.claude(CLAUDE, folder(), 60);
        home.codex(CODEX, folder(), 120);
        home
    }

    async fn host(&self, herdr: FakeHerdr) -> RelayHost {
        let transcripts = TranscriptEnvironment {
            home: Some(self.0.path().to_owned()),
            ..TranscriptEnvironment::default()
        };
        let configure = move |config| HostServiceConfig {
            transcripts: transcripts.clone(),
            ..config
        };
        RelayHost::start_with(herdr, configure).await
    }
}

fn ids(listed: &PastSessions) -> Vec<(&str, &str)> {
    let sessions = listed.sessions.iter();
    sessions.map(|session| (session.id.as_str(), session.agent.as_str())).collect()
}

async fn past_sessions_of_the_whole_host_are_listed_newest_first(way: Way) {
    let home = Home::with_sessions();
    let host = home.host(herdr_for_launching().await).await;
    let connection = host.connect_read_only(way).await;

    let listed = within(connection.recent_sessions()).await.unwrap();

    assert_eq!(ids(&listed), [(ELSEWHERE, "claude"), (CLAUDE, "claude"), (CODEX, "codex")]);
    assert_eq!((listed.may_have_more, listed.may_include_running), (false, false));
    let session = &listed.sessions[1];
    assert_eq!((session.agent_name.as_str(), session.folder.as_deref()), ("Claude Code", Some(folder())));
    assert_eq!(
        (session.summary.as_deref(), session.modified_at.as_str()),
        (Some("整理 帳本"), "2025-11-21T01:52:20Z")
    );
    assert!(!format!("{listed:?}").contains("帳本"), "摘要是對話內容");
}

async fn past_sessions_of_one_folder_come_from_every_agent(way: Way) {
    let home = Home::with_sessions();
    let host = home.host(herdr_for_launching().await).await;
    let connection = host.connect_read_only(way).await;

    let listed = within(connection.sessions_in(folder())).await.unwrap();

    assert_eq!(ids(&listed), [(CLAUDE, "claude"), (CODEX, "codex")]);
    assert_eq!(
        (listed.may_have_more, listed.may_include_running),
        (false, true),
        "指定資料夾時主機不排除正在執行的"
    );
    assert_eq!(within(connection.sessions_in("relative")).await.unwrap_err(), Error::InvalidFolder);
}

async fn a_shortened_list_says_so(way: Way) {
    let home = Home(tempfile::tempdir().unwrap());
    for number in 0..51 {
        home.claude(&format!("{number:08}-0000-4000-8000-000000000000"), folder(), number);
    }
    let host = home.host(herdr_for_launching().await).await;
    let connection = host.connect(way).await;

    for listed in [within(connection.recent_sessions()).await, within(connection.sessions_in(folder())).await] {
        let listed = listed.unwrap();
        assert_eq!((listed.sessions.len(), listed.may_have_more), (50, true));
    }
}

async fn sessions_that_are_running_are_left_out_or_recognised(way: Way) {
    let herdr = herdr_for_launching().await;
    let mut running = snapshot(&[("w1", &[("w1:t1", "w1:p1", Some("idle")), ("w1:t1", "w1:p2", Some("idle"))])]);
    let session = json!({"source": "herdr:claude", "agent": "claude", "kind": "id", "value": CLAUDE});
    running["result"]["snapshot"]["agents"][1]["agent_session"] = session;
    herdr.set_reply("session.snapshot", running);
    let home = Home::with_sessions();
    let host = home.host(herdr).await;
    let connection = host.connect(way).await;

    let listed = within(connection.recent_sessions()).await.unwrap();
    assert_eq!(ids(&listed), [(ELSEWHERE, "claude"), (CODEX, "codex")]);

    let workspaces = within(connection.workspaces()).await.unwrap();
    let listed = within(connection.sessions_in(folder())).await.unwrap();
    let open: Vec<bool> = listed.sessions.iter().map(|session| session.is_open_in(&workspaces)).collect();
    assert_eq!(open, [true, false], "不是 Tab 的第一個 Agent 也認得出來");

    host.herdr.set_reply("session.snapshot", refusal("something_new"));
    let listed = within(connection.recent_sessions()).await.unwrap();
    assert_eq!((listed.sessions.len(), listed.may_include_running), (3, true), "主機讀不到 herdr 時無法確認");
}

async fn past_session(way: Way, host: &RelayHost, id: &str) -> PastSession {
    let connection = host.connect_read_only(way).await;
    let listed = within(connection.recent_sessions()).await.unwrap();
    listed.sessions.into_iter().find(|session| session.id.as_str() == id).unwrap()
}

async fn a_past_session_is_resumed_in_a_new_tab(way: Way) {
    let home = Home::with_sessions();
    let host = home.host(herdr_for_launching().await).await;
    let connection = host.connect(way).await;

    for (id, arguments) in [(CLAUDE, json!(["--resume", CLAUDE])), (CODEX, json!(["--no-daemon", "resume", CODEX]))] {
        let session = past_session(way, &host, id).await;
        let launch = AgentLaunch::resume(&new_tab(&connection).await, &session).unwrap();
        ready_agent(&connection, &launch).await;
        ready_agent(&connection, &launch).await;

        let started = sent(&host.herdr, "agent.start").pop().unwrap();
        assert_eq!((&started["kind"], &started["args"]), (&json!(session.agent.as_str()), &arguments));
    }
    assert_eq!(host.herdr.count("agent.start"), 2, "同一次再送也不會重做");
}

async fn a_session_that_was_not_resumed_says_why(way: Way) {
    let home = Home::with_sessions();
    let host = home.host(herdr_for_launching().await).await;
    let connection = host.connect(way).await;
    let session = past_session(way, &host, CLAUDE).await;
    let tab = new_tab(&connection).await;
    let resume = || AgentLaunch::resume(&tab, &session).unwrap();

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.start_agent(&resume())).await.unwrap_err(), Error::ReadOnly);
    assert_eq!(host.herdr.count("agent.start"), 0);

    host.herdr.reply_once("agent.start", recorded("error.agent-start-pane-not-found.ndjson"));
    assert_eq!(within(connection.start_agent(&resume())).await.unwrap_err(), Error::PaneGone);

    std::fs::remove_dir_all(home.0.path().join(".claude")).unwrap();
    assert_eq!(within(connection.start_agent(&resume())).await.unwrap_err(), Error::SessionGone);
    assert_eq!(host.herdr.count("agent.start"), 1);
}

async fn a_resume_whose_outcome_is_unknown_is_not_repeated(way: Way) {
    let home = Home::with_sessions();
    let host = home.host(herdr_for_launching().await).await;
    let connection = Arc::new(host.connect(way).await);
    let session = past_session(way, &host, CLAUDE).await;
    let launch = AgentLaunch::resume(&new_tab(&connection).await, &session).unwrap();
    let _gate = host.herdr.hold_next("agent.start");
    let resuming = tokio::spawn({
        let connection = connection.clone();
        async move { connection.start_agent(&launch).await }
    });
    host.herdr.wait_until(|herdr| herdr.count("agent.start") == 1).await;
    let host = host.restart().await;

    let resumed: Result<Launched, Error> = within(resuming).await.unwrap();
    assert_eq!(resumed.unwrap_err(), Error::OutcomeUnknown);
    assert_eq!((host.herdr.count("tab.create"), host.herdr.count("agent.start")), (1, 1));
}

crate::each_way! {
    past_sessions_of_the_whole_host_are_listed_newest_first
    past_sessions_of_one_folder_come_from_every_agent
    a_shortened_list_says_so
    sessions_that_are_running_are_left_out_or_recognised
    a_past_session_is_resumed_in_a_new_tab
    a_session_that_was_not_resumed_says_why
    a_resume_whose_outcome_is_unknown_is_not_repeated
}

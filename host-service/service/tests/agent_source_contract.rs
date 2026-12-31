//! 每個 Agent 來源 adapter 都要通過的契約(raychiutw/purrdr.host#446、ADR-0042)。新的 adapter 實作 `Rig` 並加進 `contract!`。

use crate::support;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{BoxStream, StreamExt};
use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::agent_source::{
    ActFailure, ActResult, ActTarget, Action, AgentSource, Answer, ConversationChange, Outcome, ReadAt, ReadRequest, Reading, RequestContent, RequestEnd,
    SourceChange, SourceFailure, SourceOption, SourceRequest, SourceSession, Unavailable,
};
use purrdr_host_service::herdr_source::HerdrSource;
use purrdr_host_service::orca::{OrcaOptions, OrcaSource, Pairing, PairingStore, supervisor};
use purrdr_host_service::protocol::{AgentCapability, AgentStatus, ConversationPage, PermissionOptionSemantic, TranscriptStreamEnd};
use purrdr_host_service::service_log::ServiceLog;
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::fake_orca::{Answer as OrcaAnswer, FakeOrca, recorded_request};
use support::memory_source::{MemorySource, session};
use support::{FakeHerdr, HANG_LIMIT, recorded};

/// 一個來源與它背後的工具。工具裡一開始有兩段對話,都閒置,`first` 那段可讀。
trait Rig {
    async fn start() -> Self;
    fn source(&self) -> Arc<dyn AgentSource>;
    fn first(&self) -> &str;
    fn second(&self) -> &str;
    fn say(&self, text: &str);
    /// `status` 是 `None` 時,工具報出主機不認得的狀態。
    fn change_status(&self, key: &str, status: Option<AgentStatus>);
    async fn disconnect(&self);
    /// 重新可用,只剩 `second` 那段對話。
    async fn reconnect_with_second_only(&self);
    fn replace_first_conversation(&self);
    fn remove_first(&self);
}

trait ActRig: Rig {
    /// 沒有事情在做時送出訊息,工具最多證明到哪裡。
    const SENT: Outcome = Outcome::Confirmed;
    /// `first` 那段對話開始一輪。
    fn begin_turn(&self) {}
    fn lose_evidence(&self);
    fn received(&self) -> usize;
    /// 不宣告能回答的工具。
    async fn start_without_answers() -> Self
    where
        Self: Sized,
    {
        Self::start().await
    }
}

trait AnswerRig: ActRig {
    const KNOWS_OTHER_ANSWERS: bool = true;
    async fn start_asking() -> Self;
    fn revise_request(&self);
    fn answer_on_computer(&self, answer: Answer);
    fn withdraw_request(&self);
}

struct MemoryRig(Arc<MemorySource>);

impl Rig for MemoryRig {
    async fn start() -> Self {
        MemoryRig(MemorySource::new("memory", "記憶體", vec![capable("a"), session("b")]))
    }

    fn source(&self) -> Arc<dyn AgentSource> {
        self.0.clone()
    }

    fn first(&self) -> &str {
        "a"
    }

    fn second(&self) -> &str {
        "b"
    }

    fn say(&self, text: &str) {
        self.0.say("conversation-a", "user", text);
    }

    fn change_status(&self, key: &str, status: Option<AgentStatus>) {
        self.0.change(SourceSession {
            status: status.unwrap_or(AgentStatus::Unknown),
            ..session(key)
        });
    }

    async fn disconnect(&self) {
        self.0.unavailable(Unavailable::NotRunning);
    }

    async fn reconnect_with_second_only(&self) {
        self.0.available(vec![session("b")]);
    }

    fn replace_first_conversation(&self) {
        self.0.change(SourceSession {
            conversation: Some("conversation-new".to_owned()),
            ..capable("a")
        });
    }

    fn remove_first(&self) {
        self.0.remove("a");
    }
}

impl ActRig for MemoryRig {
    fn lose_evidence(&self) {
        self.0.act_with(Outcome::Unproven);
    }

    fn received(&self) -> usize {
        self.0.done().len()
    }
}

fn capable(key: &str) -> SourceSession {
    SourceSession {
        capabilities: vec![AgentCapability::Read, AgentCapability::Send, AgentCapability::Stop],
        ..session(key)
    }
}

fn asking(revision: &str) -> SourceSession {
    let option = |id: &str, semantic| SourceOption {
        id: id.to_owned(),
        label: id.to_owned(),
        description: None,
        semantic,
        persistent: false,
        accepts_text: false,
    };
    SourceSession {
        status: AgentStatus::Blocked,
        capabilities: vec![AgentCapability::Read, AgentCapability::Answer],
        requests: vec![SourceRequest {
            key: "ask".to_owned(),
            revision: revision.to_owned(),
            content: RequestContent::Permission {
                tool_name: "Bash".to_owned(),
                tool_input_json: "{}".to_owned(),
                options: vec![option("yes", PermissionOptionSemantic::Allow), option("no", PermissionOptionSemantic::Deny)],
            },
        }],
        ..session("a")
    }
}

impl AnswerRig for MemoryRig {
    async fn start_asking() -> Self {
        MemoryRig(MemorySource::new("memory", "記憶體", vec![asking("1"), session("b")]))
    }

    fn revise_request(&self) {
        self.0.change(asking("2"));
    }

    fn answer_on_computer(&self, answer: Answer) {
        self.0.answer_on_computer("a", "ask", answer);
    }

    fn withdraw_request(&self) {
        self.0.withdraw_request("a", "ask");
    }
}

struct HerdrRig {
    herdr: FakeHerdr,
    source: Arc<HerdrSource>,
    transcript: PathBuf,
    _home: tempfile::TempDir,
}

fn snapshot(keep: impl Fn(&str) -> bool) -> Value {
    let mut snapshot = recorded("session.snapshot.ndjson");
    for list in ["agents", "panes"] {
        let entries = snapshot["result"]["snapshot"][list].as_array_mut().unwrap();
        entries.retain(|entry| keep(entry["pane_id"].as_str().unwrap()));
        for entry in entries {
            entry["agent_status"] = json!("idle");
        }
    }
    snapshot
}

fn refusal() -> Value {
    json!({"id": "1", "error": {"code": "server_shutting_down", "message": "herdr is shutting down"}})
}

impl Rig for HerdrRig {
    async fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".claude/projects/-Users-demo-Projects-garden-journal");
        std::fs::create_dir_all(&folder).unwrap();
        let herdr = FakeHerdr::start(vec![
            ("session.snapshot", snapshot(|pane| pane != "w1:pB")),
            ("events.subscribe", recorded("events.subscribe.started.ndjson")),
            (
                "agent.prompt",
                json!({"id": "", "result": {"type": "agent_prompted", "delivery": "written_to_pty", "agent": {"agent": "claude", "agent_status": "idle"}}}),
            ),
            ("agent.wait", json!({"id": "", "result": {"type": "agent_wait_matched"}})),
            ("pane.read", recorded("pane.read.visible.ndjson")),
            ("pane.send_keys", json!({"id": "", "result": {"type": "ok"}})),
        ])
        .await;
        herdr.script_screens(vec![agent_screen("main-running"), agent_screen("background-stopped")]);
        let source = HerdrSource::new(
            herdr.socket.clone(),
            purrdr_host_service::herdr_cli::HerdrCli::at_path("/nonexistent/herdr".into(), Vec::new()),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
            &ObserverOptions {
                reconnect_initial: Duration::from_millis(20),
                reconnect_maximum: Duration::from_millis(80),
                ..ObserverOptions::default()
            },
        );
        HerdrRig {
            herdr,
            source: Arc::new(source),
            transcript: folder.join("00000000-0000-0000-0000-000000000001.jsonl"),
            _home: home,
        }
    }

    fn source(&self) -> Arc<dyn AgentSource> {
        self.source.clone()
    }

    fn first(&self) -> &str {
        "w1:p6"
    }

    fn second(&self) -> &str {
        "w1:pA"
    }

    fn say(&self, text: &str) {
        let line = json!({"type": "user", "uuid": text, "timestamp": "2026-12-23T01:00:00.000Z", "message": {"role": "user", "content": text}});
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.transcript).unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn change_status(&self, key: &str, status: Option<AgentStatus>) {
        let status = status.map_or(json!("a_status_from_the_future"), |status| json!(status));
        self.herdr.push_event(
            json!({"event": "pane.agent_status_changed", "data": {"agent": "claude", "agent_status": status, "pane_id": key, "workspace_id": "w1"}}),
        );
    }

    async fn disconnect(&self) {
        self.herdr.set_reply("session.snapshot", refusal());
        self.herdr.set_reply("events.subscribe", refusal());
        self.herdr.end_subscriptions(None);
    }

    async fn reconnect_with_second_only(&self) {
        self.herdr.set_reply("session.snapshot", snapshot(|pane| pane == "w1:pA"));
        self.herdr.set_reply("events.subscribe", recorded("events.subscribe.started.ndjson"));
    }

    fn replace_first_conversation(&self) {
        let mut replaced = snapshot(|pane| pane != "w1:pB");
        for list in ["agents", "panes"] {
            for entry in replaced["result"]["snapshot"][list].as_array_mut().unwrap() {
                if entry["pane_id"] == self.first() && entry["agent_session"].is_object() {
                    entry["agent_session"]["value"] = json!("00000000-0000-0000-0000-00000000000f");
                }
            }
        }
        self.herdr.set_reply("session.snapshot", replaced);
        self.change_status(self.first(), Some(AgentStatus::Working));
    }

    fn remove_first(&self) {
        self.herdr.set_reply("session.snapshot", snapshot(|pane| pane == "w1:pA"));
        self.change_status(self.first(), Some(AgentStatus::Working));
    }
}

impl ActRig for HerdrRig {
    fn lose_evidence(&self) {
        let timeout = json!({"id": "", "error": {"code": "timeout", "message": "timed out"}});
        self.herdr.set_reply("agent.wait", timeout);
        self.herdr.script_screens(vec![agent_screen("main-running")]);
    }

    fn received(&self) -> usize {
        let is_action = |request: &&Value| request["method"] == "agent.prompt" || request["params"]["keys"] == json!(["esc"]);
        self.herdr.requests().iter().filter(is_action).count()
    }
}

fn agent_screen(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../protocol/agent-stop-screens/{name}.txt"));
    std::fs::read_to_string(path).unwrap()
}

struct OrcaRig {
    orca: Arc<tokio::sync::Mutex<FakeOrca>>,
    source: Arc<OrcaSource>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _state: tempfile::TempDir,
}

const CHATS: [(&str, &str); 2] = [("chat-a", "session-a"), ("chat-b", "session-b")];

impl OrcaRig {
    async fn with(prepare: impl FnOnce(&FakeOrca)) -> Self {
        OrcaRig::showing(|orca| {
            for (root, session) in CHATS {
                orca.open_chat(root, session);
            }
            prepare(orca);
        })
        .await
    }

    async fn showing(prepare: impl FnOnce(&FakeOrca)) -> Self {
        let orca = FakeOrca::start().await;
        prepare(&orca);
        let state = tempfile::tempdir().unwrap();
        PairingStore::new(state.path()).save(&Pairing::from_link(&orca.link()).unwrap()).unwrap();
        let options = OrcaOptions {
            backoff_start: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
            ..OrcaOptions::default()
        };
        let (control, supervising) = supervisor::spawn(state.path(), options, ServiceLog::under(state.path()));
        let (source, following) = OrcaSource::start(&control, state.path());
        assert!(matches!(next(&mut source.watch()).await, SourceChange::Listed(_)));
        OrcaRig {
            orca: Arc::new(tokio::sync::Mutex::new(orca)),
            source,
            tasks: vec![supervising, following],
            _state: state,
        }
    }

    fn orca(&self) -> tokio::sync::MutexGuard<'_, FakeOrca> {
        self.orca.try_lock().unwrap()
    }
}

impl Drop for OrcaRig {
    fn drop(&mut self) {
        self.tasks.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

impl Rig for OrcaRig {
    async fn start() -> Self {
        OrcaRig::with(|_| {}).await
    }

    fn source(&self) -> Arc<dyn AgentSource> {
        self.source.clone()
    }

    fn first(&self) -> &str {
        CHATS[0].0
    }

    fn second(&self) -> &str {
        CHATS[1].0
    }

    fn say(&self, text: &str) {
        self.orca().say(CHATS[0].1, "user", text);
    }

    fn change_status(&self, key: &str, status: Option<AgentStatus>) {
        let (_, session) = CHATS.into_iter().find(|(root, _)| *root == key).unwrap();
        let status = match status {
            Some(AgentStatus::Working) => "working",
            Some(AgentStatus::Blocked) => "attention",
            Some(AgentStatus::Idle) => "idle",
            _ => "a_status_from_the_future",
        };
        self.orca().change_summary(session, json!({ "status": status }));
    }

    async fn disconnect(&self) {
        self.orca.lock().await.stop().await;
    }

    async fn reconnect_with_second_only(&self) {
        let mut orca = self.orca.lock().await;
        orca.close_chat(CHATS[0].0);
        orca.listen().await;
        let mut changes = self.source.watch();
        while keys(&listed(&mut changes).await) != [CHATS[1].0] {}
    }

    fn replace_first_conversation(&self) {
        self.orca().open_chat(CHATS[0].0, "session-a2");
    }

    fn remove_first(&self) {
        self.orca().close_chat(CHATS[0].0);
        self.orca().forget_summary(CHATS[0].1);
    }
}

impl ActRig for OrcaRig {
    const SENT: Outcome = Outcome::Accepted;

    fn begin_turn(&self) {
        self.orca().begin_turn(CHATS[0].1);
    }

    fn lose_evidence(&self) {
        let refusal = json!({"code": "agent_session_operation_unknown", "message": "unknown", "details": {"reason": "outcomeUnknown"}});
        self.orca().answer_actions(Some(OrcaAnswer::Result(json!({"ok": false, "refusal": refusal}))));
    }

    fn received(&self) -> usize {
        self.orca().actions().len()
    }

    async fn start_without_answers() -> Self {
        let without = |status: &mut Value| {
            let capabilities = status["capabilities"].as_array_mut().unwrap();
            capabilities.retain(|capability| capability != "agent-session.question-answers.v1");
        };
        OrcaRig::with(|orca| orca.set_status(without)).await
    }
}

impl AnswerRig for OrcaRig {
    async fn start_asking() -> Self {
        let options = json!([{"id": "yes", "label": "Allow", "intent": "allow_once"}, {"id": "no", "label": "Deny", "intent": "reject_once"}]);
        let mut item = recorded_request("claude", "approval", 0);
        item["itemId"] = json!("ask");
        item["body"]["options"] = options;
        OrcaRig::with(|orca| orca.ask(CHATS[0].1, item)).await
    }

    fn revise_request(&self) {
        self.orca().revise(CHATS[0].1, "ask", json!({"title": "Allow Bash again?"}));
    }

    fn answer_on_computer(&self, answer: Answer) {
        let Answer::Option { id, .. } = answer else {
            panic!("這個請求只有選項")
        };
        let resolution = json!({"state": "resolved", "selectedOptionId": id, "resolvedByDevice": {"kind": "named", "name": "demo-mac"}});
        self.orca().resolve(CHATS[0].1, "ask", resolution);
    }

    fn withdraw_request(&self) {
        self.orca().resolve(CHATS[0].1, "ask", json!({"state": "cancelled"}));
    }
}

struct ActingTerminalRig {
    orca: OrcaRig,
    keys: [String; 2],
}

const PANE_KEYS: [&str; 2] = [
    "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-00000000000a",
    "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-00000000000b",
];
const ROOTS: [&str; 2] = ["root-a", "root-b"];

fn protocol_file(path: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol").join(path)).unwrap()
}

fn composer(draft: &str) -> String {
    let screen = protocol_file("agent-controls-switch-screens/claude-composer-placeholder.txt");
    let hint = "\u{1b}[2mTry \"refactor <filepath>\"";
    if draft.is_empty() { screen } else { screen.replace(hint, draft) }
}

fn approval() -> String {
    let cases: Value = serde_json::from_str(&protocol_file("screen-prompt-cases.json")).unwrap();
    let mut cases = cases["cases"].as_array().unwrap().iter();
    let case = cases.find(|case| case["name"] == "claude-bash-permission").unwrap();
    case["screen"].as_str().unwrap().to_owned()
}

impl ActingTerminalRig {
    async fn with(agent: &str, screen: &str, state: &str) -> Self {
        let orca = OrcaRig::showing(|orca| {
            for (pane_key, root) in PANE_KEYS.into_iter().zip(ROOTS) {
                orca.open_agent_terminal(pane_key, root, agent, screen);
                orca.change_row(root, json!({ "state": state }));
                orca.react(pane_key, "\u{1b}[200~繼續\u{1b}[201~", &composer("\u{1b}[0m繼續"));
                orca.react(pane_key, "\r", &composer(""));
            }
        })
        .await;
        let sessions = listed(&mut orca.source.watch()).await;
        let key = |root: &str| {
            let session = sessions.iter().find(|session| session.conversation.as_deref() == Some(root));
            session.unwrap().key.clone()
        };
        let keys = ROOTS.map(key);
        ActingTerminalRig { orca, keys }
    }

    fn orca(&self) -> tokio::sync::MutexGuard<'_, FakeOrca> {
        self.orca.orca()
    }
}

impl Rig for ActingTerminalRig {
    async fn start() -> Self {
        ActingTerminalRig::with("claude", &composer(""), "done").await
    }

    fn source(&self) -> Arc<dyn AgentSource> {
        self.orca.source()
    }

    fn first(&self) -> &str {
        &self.keys[0]
    }

    fn second(&self) -> &str {
        &self.keys[1]
    }

    fn say(&self, _: &str) {
        unimplemented!("動作的契約不讀對話")
    }

    fn change_status(&self, _: &str, _: Option<AgentStatus>) {
        unimplemented!("動作的契約不看狀態")
    }

    async fn disconnect(&self) {
        self.orca.disconnect().await;
    }

    async fn reconnect_with_second_only(&self) {
        let mut orca = self.orca.orca.lock().await;
        orca.close_chat(ROOTS[0]);
        orca.listen().await;
        let mut changes = self.source().watch();
        while keys(&listed(&mut changes).await) != [self.second()] {}
    }

    fn replace_first_conversation(&self) {
        self.orca().change_row(ROOTS[0], json!({"orcaSessionId": "root-a2"}));
    }

    fn remove_first(&self) {
        self.orca().close_chat(ROOTS[0]);
    }
}

impl ActRig for ActingTerminalRig {
    const SENT: Outcome = Outcome::Accepted;

    fn begin_turn(&self) {
        let orca = self.orca();
        orca.change_row(ROOTS[0], json!({"state": "working"}));
        orca.show(PANE_KEYS[0], &agent_screen("main-running"));
        orca.react(PANE_KEYS[0], "\u{1b}", &agent_screen("background-stopped"));
    }

    fn lose_evidence(&self) {
        self.orca().stop_reacting(PANE_KEYS[0]);
    }

    fn received(&self) -> usize {
        self.orca().typed_pieces().iter().filter(|typed| *typed != "\r").count()
    }

    async fn start_without_answers() -> Self {
        ActingTerminalRig::with("grok", "", "done").await
    }
}

impl AnswerRig for ActingTerminalRig {
    const KNOWS_OTHER_ANSWERS: bool = false;

    async fn start_asking() -> Self {
        let rig = ActingTerminalRig::with("claude", &approval(), "waiting").await;
        rig.orca().react(PANE_KEYS[0], "3", &composer(""));
        rig
    }

    fn revise_request(&self) {
        self.orca().show(PANE_KEYS[0], &approval().replace("npm test", "npm publish"));
    }

    fn answer_on_computer(&self, _: Answer) {
        self.orca().show(PANE_KEYS[0], &composer(""));
    }

    fn withdraw_request(&self) {
        self.orca().show(PANE_KEYS[0], &composer(""));
    }
}

struct OrcaTerminalRig(OrcaRig);

const PANES: [&str; 2] = [
    "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc",
    "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000dd",
];

impl Rig for OrcaTerminalRig {
    async fn start() -> Self {
        let open = |orca: &FakeOrca| {
            for (pane_key, root) in [(PANES[0], "root-t"), (PANES[1], "root-u")] {
                orca.open_terminal(pane_key, root);
                orca.name_conversation(pane_key);
            }
        };
        OrcaTerminalRig(OrcaRig::with(open).await)
    }

    fn source(&self) -> Arc<dyn AgentSource> {
        self.0.source()
    }

    fn first(&self) -> &str {
        "terminal:1b1bd240d639ca8ec48f39207f4a47da"
    }

    fn second(&self) -> &str {
        CHATS[1].0
    }

    fn say(&self, text: &str) {
        self.0.orca().say_in_terminal("root-t", "user", text);
    }

    fn change_status(&self, _: &str, _: Option<AgentStatus>) {
        unreachable!("終端機的狀態在 orca_terminals 測")
    }

    async fn disconnect(&self) {
        self.0.disconnect().await;
    }

    async fn reconnect_with_second_only(&self) {
        unreachable!("重新連上在 orca_terminals 測")
    }

    fn replace_first_conversation(&self) {
        self.0.orca().clear_terminal(PANES[0], "root-t2");
    }

    fn remove_first(&self) {
        self.0.orca().close_terminal(PANES[0]);
    }
}

async fn next<T>(stream: &mut BoxStream<'static, T>) -> T {
    tokio::time::timeout(HANG_LIMIT, stream.next())
        .await
        .expect("來源一直沒有回報")
        .expect("來源的回報結束了")
}

async fn listed(changes: &mut BoxStream<'static, SourceChange>) -> Vec<SourceSession> {
    loop {
        if let SourceChange::Listed(sessions) = next(changes).await {
            return sessions;
        }
    }
}

fn keys(sessions: &[SourceSession]) -> Vec<&str> {
    let mut keys: Vec<&str> = sessions.iter().map(|session| session.key.as_str()).collect();
    keys.sort_unstable();
    keys
}

async fn status_of(changes: &mut BoxStream<'static, SourceChange>, key: &str) -> AgentStatus {
    loop {
        match next(changes).await {
            SourceChange::Changed(session) if session.key == key => return session.status,
            _ => {}
        }
    }
}

async fn the_first_report_is_the_whole_list<R: Rig>() {
    let rig = R::start().await;

    let SourceChange::Listed(sessions) = next(&mut rig.source().watch()).await else {
        panic!("第一則要是完整清單");
    };

    assert_eq!(keys(&sessions), [rig.first(), rig.second()]);
    let first = sessions.iter().find(|session| session.key == rig.first()).unwrap();
    assert_eq!(first.status, AgentStatus::Idle);
    assert!(first.conversation.is_some());
    assert!(first.capabilities.contains(&AgentCapability::Read));
}

async fn status_changes_are_reported_and_an_unclear_one_is_unknown<R: Rig>() {
    let rig = R::start().await;
    let mut changes = rig.source().watch();
    listed(&mut changes).await;

    rig.change_status(rig.first(), Some(AgentStatus::Working));
    assert_eq!(status_of(&mut changes, rig.first()).await, AgentStatus::Working);
    rig.change_status(rig.first(), Some(AgentStatus::Blocked));
    assert_eq!(status_of(&mut changes, rig.first()).await, AgentStatus::Blocked);
    rig.change_status(rig.first(), None);
    assert_eq!(status_of(&mut changes, rig.first()).await, AgentStatus::Unknown);
}

async fn a_lost_source_says_so_and_lists_everything_again_when_it_returns<R: Rig>() {
    let rig = R::start().await;
    let mut changes = rig.source().watch();
    listed(&mut changes).await;

    rig.disconnect().await;
    loop {
        if let SourceChange::Unavailable(why) = next(&mut changes).await {
            assert_eq!(why, Unavailable::NotRunning);
            break;
        }
    }
    rig.reconnect_with_second_only().await;

    assert_eq!(keys(&listed(&mut changes).await), [rig.second()]);
}

async fn read(source: &Arc<dyn AgentSource>, conversation: &str, at: ReadAt, limit: usize) -> Reading {
    let request = ReadRequest {
        at,
        limit,
        max_bytes: None,
        agent_messages: false,
    };
    match source.read(conversation, request).await {
        Ok(reading) => reading,
        Err(failure) => panic!("讀不到對話:{failure:?}"),
    }
}

fn texts(page: &ConversationPage) -> Vec<String> {
    page.messages
        .iter()
        .map(|message| serde_json::from_str::<Value>(message).unwrap()["parts"][0]["text"].as_str().unwrap().to_owned())
        .collect()
}

async fn first_conversation<R: Rig>(rig: &R) -> String {
    let sessions = listed(&mut rig.source().watch()).await;
    let first = sessions.into_iter().find(|session| session.key == rig.first()).unwrap();
    first.conversation.unwrap()
}

async fn pages_and_updates_neither_repeat_nor_miss_a_message<R: Rig>() {
    let rig = R::start().await;
    for text in ["一", "二", "三", "四", "五"] {
        rig.say(text);
    }
    let conversation = first_conversation(&rig).await;
    let source = rig.source();

    let mut latest = read(&source, &conversation, ReadAt::Latest, 2).await;
    assert!(latest.page.reset);
    assert_eq!(texts(&latest.page), ["四", "五"]);

    let older = read(&source, &conversation, ReadAt::Before(latest.page.older_cursor.unwrap()), 2).await;
    assert!(!older.page.reset);
    assert_eq!(texts(&older.page), ["二", "三"]);
    let oldest = read(&source, &conversation, ReadAt::Before(older.page.older_cursor.unwrap()), 2).await;
    assert_eq!(texts(&oldest.page), ["一"]);
    assert_eq!(oldest.page.older_cursor, None);

    rig.say("六");
    let ConversationChange::Page(update) = next(&mut latest.updates).await else {
        panic!("對話沒有結束");
    };
    assert!(!update.reset);
    assert_eq!(texts(&update), ["六"]);

    rig.say("七");
    let resumed = read(&source, &conversation, ReadAt::After(update.cursor.unwrap()), 2).await;
    assert!(!resumed.page.reset);
    assert_eq!(texts(&resumed.page), ["七"]);
}

async fn end_of(updates: &mut BoxStream<'static, ConversationChange>) -> TranscriptStreamEnd {
    loop {
        if let ConversationChange::Ended(why) = next(updates).await {
            return why;
        }
    }
}

async fn followed<R: Rig>(rig: &R) -> BoxStream<'static, ConversationChange> {
    rig.say("一");
    let conversation = first_conversation(rig).await;
    let mut updates = read(&rig.source(), &conversation, ReadAt::Latest, 10).await.updates;
    rig.say("二");
    let ConversationChange::Page(page) = next(&mut updates).await else {
        panic!("對話沒有結束");
    };
    assert_eq!(texts(&page), ["二"]);
    updates
}

async fn updates_end_when_the_conversation_is_swapped<R: Rig>() {
    let rig = R::start().await;
    let mut updates = followed(&rig).await;

    rig.replace_first_conversation();

    assert_eq!(end_of(&mut updates).await, TranscriptStreamEnd::Replaced);
}

async fn updates_end_when_the_conversation_is_removed<R: Rig>() {
    let rig = R::start().await;
    let mut updates = followed(&rig).await;

    rig.remove_first();

    assert_eq!(end_of(&mut updates).await, TranscriptStreamEnd::Absent);
}

async fn updates_end_when_the_source_is_lost<R: Rig>() {
    let rig = R::start().await;
    let mut updates = followed(&rig).await;

    rig.disconnect().await;

    assert_eq!(end_of(&mut updates).await, TranscriptStreamEnd::Unreadable);
}

async fn a_cursor_that_no_longer_fits_starts_over<R: Rig>() {
    let rig = R::start().await;
    rig.say("一");
    let conversation = first_conversation(&rig).await;

    let reading = read(&rig.source(), &conversation, ReadAt::After("不是游標".to_owned()), 10).await;

    assert!(reading.page.reset);
    assert_eq!(texts(&reading.page), ["一"]);
}

async fn a_conversation_the_source_does_not_know_is_refused<R: Rig>() {
    let rig = R::start().await;
    rig.say("一");

    for unknown in ["", "../../etc/passwd", "conversation-z", "[\"claude\",\"\",\"id\",\"../../x\"]"] {
        let request = ReadRequest {
            at: ReadAt::Latest,
            limit: 10,
            max_bytes: None,
            agent_messages: false,
        };
        let refused = rig.source().read(unknown, request).await;
        assert!(matches!(refused, Err(SourceFailure::Conversation(_))), "{unknown}");
    }
}

async fn target<R: Rig>(rig: &R, key: &str) -> ActTarget {
    let sessions = listed(&mut rig.source().watch()).await;
    let session = sessions.into_iter().find(|session| session.key == key).unwrap();
    ActTarget {
        session: session.key,
        conversation: session.conversation,
    }
}

fn send(text: &str) -> Action {
    Action::Send { text: text.to_owned() }
}

fn answer(request: &SourceRequest, semantic: PermissionOptionSemantic) -> Action {
    Action::Answer {
        request: request.key.clone(),
        revision: request.revision.clone(),
        answer: choose(option(request, semantic)),
    }
}

fn option(request: &SourceRequest, semantic: PermissionOptionSemantic) -> &str {
    let RequestContent::Permission { options, .. } = &request.content else {
        panic!("這個請求只有選項")
    };
    &options.iter().find(|option| option.semantic == semantic).unwrap().id
}

async fn asked<R: Rig>(rig: &R, known: Option<&SourceRequest>) -> SourceRequest {
    let mut changes = rig.source().watch();
    loop {
        let sessions = match next(&mut changes).await {
            SourceChange::Listed(sessions) => sessions,
            SourceChange::Changed(session) => vec![*session],
            _ => continue,
        };
        let first = sessions.into_iter().find(|session| session.key == rig.first());
        let request = first.and_then(|session| session.requests.into_iter().next());
        if let Some(request) = request.filter(|request| known != Some(request)) {
            return request;
        }
    }
}

fn choose(option: &str) -> Answer {
    Answer::Option {
        id: option.to_owned(),
        message: None,
    }
}

async fn act<R: Rig>(rig: &R, target: &ActTarget, action: Action, key: &str) -> ActResult {
    rig.source().act(target.clone(), action, key).await
}

async fn the_same_key_acts_once<R: ActRig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;

    let source = rig.source();
    let (once, again) = tokio::join!(
        source.act(first.clone(), send("繼續"), "key-1"),
        source.act(first.clone(), send("繼續"), "key-1")
    );
    assert_eq!((once, again), (Ok(R::SENT), Ok(R::SENT)));
    assert_eq!(act(&rig, &first, send("繼續"), "key-1").await, Ok(R::SENT));
    assert_eq!(rig.received(), 1);

    assert_eq!(act(&rig, &first, send("繼續"), "key-2").await, Ok(R::SENT));
    assert_eq!(rig.received(), 2);
}

async fn a_turn_can_be_stopped<R: ActRig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;
    rig.begin_turn();

    let stopped = act(&rig, &first, Action::Stop, "key").await;
    assert!(matches!(stopped, Ok(Outcome::Confirmed | Outcome::StoppedWith(_))), "{stopped:?}");
    assert_eq!(rig.received(), 1);
}

async fn a_replaced_or_unknown_conversation_receives_nothing<R: ActRig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;
    let unknown = ActTarget {
        session: "nowhere".to_owned(),
        ..first.clone()
    };
    rig.replace_first_conversation();

    for (index, target) in [&first, &unknown].into_iter().enumerate() {
        for (name, action) in [("send", send("繼續")), ("stop", Action::Stop)] {
            assert_eq!(act(&rig, target, action, &format!("{name}-{index}")).await, Err(ActFailure::Changed));
        }
    }
    assert_eq!(rig.received(), 0);
}

async fn an_undeclared_action_is_refused<R: ActRig>() {
    let rig = R::start_without_answers().await;
    let first = target(&rig, rig.first()).await;
    let undeclared = Action::Answer {
        request: "ask".to_owned(),
        revision: "1".to_owned(),
        answer: choose("yes"),
    };

    assert_eq!(act(&rig, &first, undeclared, "key").await, Err(ActFailure::Unsupported));
    assert_eq!(rig.received(), 0);
}

async fn an_action_without_evidence_is_never_confirmed<R: ActRig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;
    rig.begin_turn();
    rig.lose_evidence();

    for (key, action) in [("send", send("繼續")), ("stop", Action::Stop)] {
        let outcome = act(&rig, &first, action.clone(), key).await;
        assert!(matches!(outcome, Ok(Outcome::Accepted | Outcome::Unproven)), "{key}:{outcome:?}");
        assert_eq!(act(&rig, &first, action, key).await, outcome);
    }
    assert_eq!(rig.received(), 2);
}

async fn an_action_that_failed_did_nothing_and_can_run_later<R: ActRig>() {
    let rig = R::start().await;
    let second = target(&rig, rig.second()).await;
    let first = target(&rig, rig.first()).await;
    rig.disconnect().await;

    assert_eq!(act(&rig, &first, send("繼續"), "key").await, Err(ActFailure::Unavailable));
    assert_eq!(rig.received(), 0);

    rig.reconnect_with_second_only().await;
    assert_eq!(act(&rig, &first, send("繼續"), "key").await, Err(ActFailure::Changed));
    assert_ne!(act(&rig, &second, send("繼續"), "key").await, Err(ActFailure::Unavailable));
}

async fn an_answer_reaches_the_request_it_was_given_for<R: AnswerRig>() {
    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    let denied = answer(&asked(&rig, None).await, PermissionOptionSemantic::Deny);

    assert_eq!(act(&rig, &first, denied.clone(), "key").await, Ok(Outcome::Confirmed));
    assert_eq!(act(&rig, &first, denied, "key").await, Ok(Outcome::Confirmed));
    assert_eq!(rig.received(), 1);
}

async fn an_answer_to_a_changed_answered_or_missing_request_does_nothing<R: AnswerRig>() {
    use PermissionOptionSemantic::{Allow, Deny};
    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    let request = asked(&rig, None).await;
    rig.revise_request();
    assert_eq!(act(&rig, &first, answer(&request, Allow), "1").await, Err(ActFailure::Changed));
    let revised = asked(&rig, Some(&request)).await;
    let denied = choose(option(&revised, Deny));
    rig.answer_on_computer(denied.clone());
    let elsewhere = act(&rig, &first, answer(&revised, Allow), "2").await;
    if R::KNOWS_OTHER_ANSWERS {
        assert!(matches!(&elsewhere, Err(ActFailure::AnsweredElsewhere(None))) || elsewhere == Err(ActFailure::AnsweredElsewhere(Some(denied))));
    } else {
        assert_eq!(elsewhere, Err(ActFailure::Gone));
    }
    assert_eq!(rig.received(), 0);

    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    let request = asked(&rig, None).await;
    rig.withdraw_request();
    assert_eq!(act(&rig, &first, answer(&request, Allow), "3").await, Err(ActFailure::Gone));
    assert_eq!(rig.received(), 0);
}

async fn how_a_request_ended_is_told_apart_or_unknown<R: AnswerRig>() {
    use PermissionOptionSemantic::Deny;
    let known = |end: RequestEnd| R::KNOWS_OTHER_ANSWERS.then_some(end);

    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    let request = asked(&rig, None).await;
    assert_eq!(rig.source().request_end(&first, &request.key).await, None);
    act(&rig, &first, answer(&request, Deny), "key").await.unwrap();
    assert_eq!(rig.source().request_end(&first, &request.key).await, known(RequestEnd::AnsweredHere));

    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    let request = asked(&rig, None).await;
    rig.answer_on_computer(choose(option(&request, Deny)));
    assert_eq!(rig.source().request_end(&first, &request.key).await, known(RequestEnd::AnsweredElsewhere));

    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    let request = asked(&rig, None).await;
    rig.withdraw_request();
    assert_eq!(rig.source().request_end(&first, &request.key).await, known(RequestEnd::Gone));

    rig.disconnect().await;
    assert_eq!(rig.source().request_end(&first, &request.key).await, None);
}

macro_rules! contract {
    ($adapter:ident, $rig:ty) => {
        mod $adapter {
            use super::*;

            #[tokio::test]
            async fn the_first_report_is_the_whole_list() {
                super::the_first_report_is_the_whole_list::<$rig>().await;
            }

            #[tokio::test]
            async fn status_changes_are_reported_and_an_unclear_one_is_unknown() {
                super::status_changes_are_reported_and_an_unclear_one_is_unknown::<$rig>().await;
            }

            #[tokio::test]
            async fn a_lost_source_says_so_and_lists_everything_again_when_it_returns() {
                super::a_lost_source_says_so_and_lists_everything_again_when_it_returns::<$rig>().await;
            }
        }
    };
}

macro_rules! read_contract {
    ($source:ident, $rig:ty) => {
        mod $source {
            use super::*;

            #[tokio::test]
            async fn pages_and_updates_neither_repeat_nor_miss_a_message() {
                super::pages_and_updates_neither_repeat_nor_miss_a_message::<$rig>().await;
            }

            #[tokio::test]
            async fn updates_end_when_the_conversation_is_swapped() {
                super::updates_end_when_the_conversation_is_swapped::<$rig>().await;
            }

            #[tokio::test]
            async fn updates_end_when_the_conversation_is_removed() {
                super::updates_end_when_the_conversation_is_removed::<$rig>().await;
            }

            #[tokio::test]
            async fn updates_end_when_the_source_is_lost() {
                super::updates_end_when_the_source_is_lost::<$rig>().await;
            }

            #[tokio::test]
            async fn a_cursor_that_no_longer_fits_starts_over() {
                super::a_cursor_that_no_longer_fits_starts_over::<$rig>().await;
            }

            #[tokio::test]
            async fn a_conversation_the_source_does_not_know_is_refused() {
                super::a_conversation_the_source_does_not_know_is_refused::<$rig>().await;
            }
        }
    };
}

macro_rules! act_contract {
    ($adapter:ident, $rig:ty) => {
        mod $adapter {
            use super::*;

            #[tokio::test]
            async fn the_same_key_acts_once() {
                super::the_same_key_acts_once::<$rig>().await;
            }

            #[tokio::test]
            async fn a_turn_can_be_stopped() {
                super::a_turn_can_be_stopped::<$rig>().await;
            }

            #[tokio::test]
            async fn a_replaced_or_unknown_conversation_receives_nothing() {
                super::a_replaced_or_unknown_conversation_receives_nothing::<$rig>().await;
            }

            #[tokio::test]
            async fn an_undeclared_action_is_refused() {
                super::an_undeclared_action_is_refused::<$rig>().await;
            }

            #[tokio::test]
            async fn an_action_without_evidence_is_never_confirmed() {
                super::an_action_without_evidence_is_never_confirmed::<$rig>().await;
            }

            #[tokio::test]
            async fn an_action_that_failed_did_nothing_and_can_run_later() {
                super::an_action_that_failed_did_nothing_and_can_run_later::<$rig>().await;
            }
        }
    };
}

macro_rules! answer_contract {
    ($adapter:ident, $rig:ty) => {
        mod $adapter {
            use super::*;

            #[tokio::test]
            async fn an_answer_reaches_the_request_it_was_given_for() {
                super::an_answer_reaches_the_request_it_was_given_for::<$rig>().await;
            }

            #[tokio::test]
            async fn an_answer_to_a_changed_answered_or_missing_request_does_nothing() {
                super::an_answer_to_a_changed_answered_or_missing_request_does_nothing::<$rig>().await;
            }

            #[tokio::test]
            async fn how_a_request_ended_is_told_apart_or_unknown() {
                super::how_a_request_ended_is_told_apart_or_unknown::<$rig>().await;
            }
        }
    };
}

contract!(memory, MemoryRig);
contract!(herdr, HerdrRig);
contract!(orca, OrcaRig);
read_contract!(memory_reading, MemoryRig);
read_contract!(herdr_reading, HerdrRig);
read_contract!(orca_reading, OrcaRig);
read_contract!(orca_terminal_reading, OrcaTerminalRig);
act_contract!(memory_actions, MemoryRig);
act_contract!(herdr_actions, HerdrRig);
act_contract!(orca_actions, OrcaRig);
answer_contract!(memory_answers, MemoryRig);
answer_contract!(orca_answers, OrcaRig);
act_contract!(orca_terminal_actions, ActingTerminalRig);
answer_contract!(orca_terminal_answers, ActingTerminalRig);

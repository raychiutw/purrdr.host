//! 每個 Agent 來源 adapter 都要通過的契約(raychiutw/purrdr.host#446、ADR-0042)。新的 adapter 實作 `Rig` 並加進 `contract!`。

use crate::support;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{BoxStream, StreamExt};
use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::agent_source::{
    ActFailure, ActResult, ActTarget, Action, AgentSource, Answer, ConversationChange, Outcome, ReadAt, ReadRequest, Reading, RequestContent, SourceChange,
    SourceFailure, SourceOption, SourceRequest, SourceSession, Unavailable,
};
use purrdr_host_service::herdr_source::HerdrSource;
use purrdr_host_service::protocol::{AgentCapability, AgentStatus, ConversationPage, PermissionOptionSemantic};
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::memory_source::{MemorySource, session};
use support::{FakeHerdr, recorded};

/// 一個來源與它背後的工具。工具裡一開始有兩段對話,都閒置,`first` 那段可讀。
trait Rig {
    async fn start() -> Self;
    fn source(&self) -> Arc<dyn AgentSource>;
    fn first(&self) -> &str;
    fn second(&self) -> &str;
    fn say(&self, text: &str);
    /// `status` 是 `None` 時,工具報出主機不認得的狀態。
    fn change_status(&self, key: &str, status: Option<AgentStatus>);
    fn disconnect(&self);
    /// 重新可用,只剩 `second` 那段對話。
    fn reconnect_with_second_only(&self);
    fn replace_first_conversation(&self);
    fn lose_evidence(&self);
    fn received(&self) -> usize;
}

trait AnswerRig: Rig {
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

    fn disconnect(&self) {
        self.0.unavailable(Unavailable::NotRunning);
    }

    fn reconnect_with_second_only(&self) {
        self.0.available(vec![session("b")]);
    }

    fn replace_first_conversation(&self) {
        self.0.change(SourceSession {
            conversation: Some("conversation-new".to_owned()),
            ..capable("a")
        });
    }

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

    fn disconnect(&self) {
        self.herdr.set_reply("session.snapshot", refusal());
        self.herdr.set_reply("events.subscribe", refusal());
        self.herdr.end_subscriptions(None);
    }

    fn reconnect_with_second_only(&self) {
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
    }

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

async fn next<T>(stream: &mut BoxStream<'static, T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), stream.next())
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

    rig.disconnect();
    loop {
        if let SourceChange::Unavailable(why) = next(&mut changes).await {
            assert_eq!(why, Unavailable::NotRunning);
            break;
        }
    }
    rig.reconnect_with_second_only();

    assert_eq!(keys(&listed(&mut changes).await), [rig.second()]);
}

async fn read(source: &Arc<dyn AgentSource>, conversation: &str, at: ReadAt, limit: usize) -> Reading {
    let request = ReadRequest { at, limit, max_bytes: None };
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

fn answer(revision: &str, option: &str) -> Action {
    Action::Answer {
        request: "ask".to_owned(),
        revision: revision.to_owned(),
        answer: choose(option),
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

async fn the_same_key_acts_once<R: Rig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;

    let source = rig.source();
    let (once, again) = tokio::join!(
        source.act(first.clone(), send("繼續"), "key-1"),
        source.act(first.clone(), send("繼續"), "key-1")
    );
    assert_eq!((once, again), (Ok(Outcome::Confirmed), Ok(Outcome::Confirmed)));
    assert_eq!(act(&rig, &first, send("繼續"), "key-1").await, Ok(Outcome::Confirmed));
    assert_eq!(rig.received(), 1);

    assert_eq!(act(&rig, &first, send("繼續"), "key-2").await, Ok(Outcome::Confirmed));
    assert_eq!(rig.received(), 2);
}

async fn a_turn_can_be_stopped<R: Rig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;

    assert_eq!(act(&rig, &first, Action::Stop, "key").await, Ok(Outcome::Confirmed));
    assert_eq!(rig.received(), 1);
}

async fn a_replaced_or_unknown_conversation_receives_nothing<R: Rig>() {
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

async fn an_undeclared_action_is_refused<R: Rig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;

    assert_eq!(act(&rig, &first, answer("1", "yes"), "key").await, Err(ActFailure::Unsupported));
    assert_eq!(rig.received(), 0);
}

async fn an_action_without_evidence_is_never_confirmed<R: Rig>() {
    let rig = R::start().await;
    let first = target(&rig, rig.first()).await;
    rig.lose_evidence();

    for (key, action) in [("send", send("繼續")), ("stop", Action::Stop)] {
        let outcome = act(&rig, &first, action.clone(), key).await;
        assert!(matches!(outcome, Ok(Outcome::Accepted | Outcome::Unproven)), "{key}:{outcome:?}");
        assert_eq!(act(&rig, &first, action, key).await, outcome);
    }
    assert_eq!(rig.received(), 2);
}

async fn an_action_that_failed_did_nothing_and_can_run_later<R: Rig>() {
    let rig = R::start().await;
    let second = target(&rig, rig.second()).await;
    let first = target(&rig, rig.first()).await;
    rig.disconnect();

    assert_eq!(act(&rig, &first, send("繼續"), "key").await, Err(ActFailure::Unavailable));
    assert_eq!(rig.received(), 0);

    rig.reconnect_with_second_only();
    assert_eq!(act(&rig, &first, send("繼續"), "key").await, Err(ActFailure::Changed));
    assert_ne!(act(&rig, &second, send("繼續"), "key").await, Err(ActFailure::Unavailable));
}

async fn an_answer_reaches_the_request_it_was_given_for<R: AnswerRig>() {
    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;

    assert_eq!(act(&rig, &first, answer("1", "no"), "key").await, Ok(Outcome::Confirmed));
    assert_eq!(act(&rig, &first, answer("1", "no"), "key").await, Ok(Outcome::Confirmed));
    assert_eq!(rig.received(), 1);
}

async fn an_answer_to_a_changed_answered_or_missing_request_does_nothing<R: AnswerRig>() {
    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    rig.revise_request();
    assert_eq!(act(&rig, &first, answer("1", "yes"), "1").await, Err(ActFailure::Changed));
    rig.answer_on_computer(choose("no"));
    let elsewhere = act(&rig, &first, answer("2", "yes"), "2").await;
    assert!(matches!(&elsewhere, Err(ActFailure::AnsweredElsewhere(None))) || elsewhere == Err(ActFailure::AnsweredElsewhere(Some(choose("no")))));
    assert_eq!(rig.received(), 0);

    let rig = R::start_asking().await;
    let first = target(&rig, rig.first()).await;
    rig.withdraw_request();
    assert_eq!(act(&rig, &first, answer("1", "yes"), "3").await, Err(ActFailure::Gone));
    assert_eq!(rig.received(), 0);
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

            #[tokio::test]
            async fn pages_and_updates_neither_repeat_nor_miss_a_message() {
                super::pages_and_updates_neither_repeat_nor_miss_a_message::<$rig>().await;
            }

            #[tokio::test]
            async fn a_cursor_that_no_longer_fits_starts_over() {
                super::a_cursor_that_no_longer_fits_starts_over::<$rig>().await;
            }

            #[tokio::test]
            async fn a_conversation_the_source_does_not_know_is_refused() {
                super::a_conversation_the_source_does_not_know_is_refused::<$rig>().await;
            }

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
        }
    };
}

contract!(memory, MemoryRig);
contract!(herdr, HerdrRig);
answer_contract!(memory_answers, MemoryRig);

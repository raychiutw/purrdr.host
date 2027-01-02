use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use purrdr_host_service::agent_source::{ActFailure, ActResult, ActTarget, Action, AgentSource, Outcome, SourceChange, SourceRequest, SourceSession};
use purrdr_host_service::orca::{OrcaOptions, OrcaSource, Pairing, PairingStore, supervisor};
use purrdr_host_service::protocol::{AgentCapability, AgentStatus};
use purrdr_host_service::service_log::ServiceLog;
use serde_json::{Value, json};

use crate::support::fake_orca::{Answer, FakeOrca, recorded_request};
use crate::support::{HANG_LIMIT, TestClient, TestHostService, start_service_paired_with_orca, unique_socket};

const CHAT: &str = "orca:chat-a";
pub(crate) const SESSION: &str = "session-a";

pub(crate) async fn orca_with_a_chat() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", SESSION);
    orca
}

pub(crate) async fn app(orca: &FakeOrca) -> (TestHostService, TestClient) {
    let service = start_service_paired_with_orca(unique_socket(), orca, None, None).await;
    let client = greet(&service).await;
    (service, client)
}

pub(crate) async fn greet(service: &TestHostService) -> TestClient {
    let mut client = hello(service).await;
    agent_until(&mut client, |agent| agent["conversation"].is_string()).await;
    client
}

pub(crate) async fn hello(service: &TestHostService) -> TestClient {
    let mut client = TestClient::connect(service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
        "accepts_agent_sources": true, "accepts_herdr_state": true});
    assert_eq!(client.request(hello).await["type"], "welcome");
    client
}

pub(crate) async fn agent_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    pane_until(client, CHAT, condition).await
}

pub(crate) async fn pane_until(client: &mut TestClient, pane: &str, condition: impl Fn(&Value) -> bool) -> Value {
    let mut agent = Value::Null;
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        let mut agents = list["agents"].as_array().into_iter().flatten();
        agent = agents.find(|agent| agent["pane_id"] == pane).cloned().unwrap_or_default();
        if condition(&agent) {
            return agent;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("對話沒有變成預期的樣子:{agent}");
}

pub(crate) async fn send(client: &mut TestClient, text: &str, key: &str) -> Value {
    let accepted = client
        .request(json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": CHAT, "text": text, "expected_session": SESSION, "idempotency_key": key}))
        .await;
    assert_eq!(accepted["type"], "request.accepted", "{accepted}");
    client.receive().await
}

#[tokio::test]
async fn a_message_reaches_the_chat_the_way_orca_expects_it() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;

    let reply = send(&mut client, "請繼續 \"下一步\"\n\t\u{1} é 🌱 </a>\n", "key").await;

    assert_eq!(reply["type"], "agent.prompt.result", "{reply}");
    assert_eq!(reply["outcome"], "accepted");
    let sent = &orca.requests("agentSession.send")[0]["params"];
    assert_eq!(
        sent["body"],
        json!({"kind": "message", "role": "user", "blocks": [{"type": "text", "text": "請繼續 \"下一步\"\n\t\u{1} é 🌱 </a>"}]})
    );
    assert_eq!(sent["delivery"], "queue-if-active");
    assert_eq!(sent["envelope"]["sessionId"], SESSION);
    assert_eq!(
        sent["envelope"]["payloadFingerprint"],
        "98dbdaded01676a75b4a8f2cfc30a94067797d3c6a982a6afa6984b831aa473a"
    );
    agent_until(&mut client, |agent| agent["status"] == "working").await;
}

pub(crate) async fn stop(client: &mut TestClient) -> Value {
    client
        .request(json!({"type": "agent.stop", "request_id": "stop", "pane_id": CHAT, "target": "turn", "expected_session": SESSION}))
        .await
}

#[tokio::test]
async fn stopping_names_the_running_turn_and_the_chat_comes_to_rest() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.begin_turn(SESSION);
    agent_until(&mut client, |agent| agent["status"] == "working").await;

    let reply = stop(&mut client).await;

    assert_eq!(reply["outcome"], "stopped", "{reply}");
    let sent = &orca.requests("agentSession.cancel")[0]["params"];
    assert_eq!(sent["turnId"], "turn-1");
    assert_eq!(
        sent["envelope"]["payloadFingerprint"],
        "c3bd64c4f25de6b69b6a2d969ce86f93c8483a9d83958c2456796f46ddfb77c9"
    );
    agent_until(&mut client, |agent| agent["status"] == "idle").await;
}

#[tokio::test]
async fn a_message_not_yet_answered_by_a_turn_can_be_stopped() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.wait_for_a_turn(SESSION);

    let reply = stop(&mut client).await;

    assert_eq!(reply["outcome"], "stopped", "{reply}");
    let sent = &orca.requests("agentSession.cancel")[0]["params"];
    assert_eq!(sent.get("turnId"), None);
    assert_eq!(
        sent["envelope"]["payloadFingerprint"],
        "12b43f918af4e0a160503e90de159bbb9095f4f5ebeee433256138ae88202e20"
    );
}

#[tokio::test]
async fn stopping_a_chat_at_rest_says_nothing_runs_and_asks_orca_for_nothing() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;

    let reply = stop(&mut client).await;

    assert_eq!(
        (&reply["code"], &reply["message"]),
        (&json!("agent_action_refused"), &json!("no turn is running")),
        "{reply}"
    );
    assert_eq!(orca.actions().len(), 0);
}

pub(crate) struct Listening {
    source: Arc<OrcaSource>,
    first_listed: Vec<SourceSession>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _state: tempfile::TempDir,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.tasks.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

impl Listening {
    pub(crate) async fn to(orca: &FakeOrca) -> Listening {
        let state = tempfile::tempdir().unwrap();
        PairingStore::new(state.path()).save(&Pairing::from_link(&orca.link()).unwrap()).unwrap();
        let (control, supervising) = supervisor::spawn(state.path(), OrcaOptions::default(), ServiceLog::under(state.path()));
        let (source, following) = OrcaSource::start(&control, state.path());
        let mut listening = Listening {
            source,
            first_listed: Vec::new(),
            tasks: vec![supervising, following],
            _state: state,
        };
        listening.first_listed = listening.sessions().await;
        listening
    }

    pub(crate) async fn sessions(&self) -> Vec<SourceSession> {
        let mut changes = self.source.watch();
        loop {
            let change = tokio::time::timeout(HANG_LIMIT, changes.next()).await.unwrap().unwrap();
            if let SourceChange::Listed(sessions) = change {
                return sessions;
            }
        }
    }

    pub(crate) async fn requests_until(&self, condition: impl Fn(&[SourceRequest]) -> bool) {
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while tokio::time::Instant::now() < deadline {
            if condition(&self.sessions().await[0].requests) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("等待中的請求沒有變成預期的樣子");
    }

    pub(crate) async fn act(&self, action: Action, key: &str) -> ActResult {
        self.act_on(SESSION, action, key).await
    }

    pub(crate) async fn act_on(&self, conversation: &str, action: Action, key: &str) -> ActResult {
        let target = ActTarget {
            session: "chat-a".to_owned(),
            conversation: Some(conversation.to_owned()),
        };
        self.source.act(target, action, key).await
    }

    async fn send(&self, key: &str) -> ActResult {
        self.act(message(), key).await
    }
}

fn message() -> Action {
    Action::Send { text: "繼續".to_owned() }
}

pub(crate) fn refused(reason: &str) -> ActResult {
    Err(ActFailure::Refused(reason.to_owned()))
}

fn submission(state: &str, more: Value) -> Answer {
    let mut submission = json!({"dispatchState": state, "reason": null});
    submission.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    Answer::Result(json!({"ok": true, "replayed": false, "value": {"clientMessageId": "m", "submission": submission}}))
}

fn queued(state: &str) -> Answer {
    Answer::Result(json!({"ok": true, "replayed": false, "value": {"clientMessageId": "m", "queued": {"messageId": "m", "position": 1, "state": state}}}))
}

pub(crate) fn refusal(code: &str, reason: &str) -> Answer {
    Answer::Result(json!({"ok": false, "refusal": {"code": code, "message": "拒絕的原因", "details": {"reason": reason}}}))
}

#[tokio::test]
async fn a_repeated_request_reaches_orca_once() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;

    let first = send(&mut client, "繼續", "same").await;
    let again = send(&mut client, "繼續", "same").await;

    assert_eq!((&first["outcome"], &again["outcome"]), (&json!("accepted"), &json!("accepted")));
    assert_eq!(orca.actions().len(), 1);
}

#[tokio::test]
async fn a_request_repeated_after_a_restart_is_the_same_operation_to_orca() {
    let orca = orca_with_a_chat().await;

    assert_eq!(Listening::to(&orca).await.send("same").await, Ok(Outcome::Accepted));
    assert_eq!(Listening::to(&orca).await.send("same").await, Ok(Outcome::Accepted));
    assert_eq!(Listening::to(&orca).await.send("other").await, Ok(Outcome::Accepted));

    let operations: Vec<Value> = orca
        .actions()
        .iter()
        .map(|sent| sent["params"]["envelope"]["clientOperationId"].clone())
        .collect();
    assert_eq!(operations[0], operations[1]);
    assert_ne!(operations[0], operations[2]);
}

#[tokio::test]
async fn a_message_to_a_busy_agent_waits_in_the_queue() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.begin_turn(SESSION);

    let reply = send(&mut client, "等等再做", "key").await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
    assert_eq!(orca.actions()[0]["params"]["delivery"], "queue-if-active");
}

#[tokio::test]
async fn a_message_does_not_answer_a_waiting_approval() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, recorded_request("claude", "approval", 0));
    agent_until(&mut client, |agent| agent["status"] == "blocked").await;

    let reply = send(&mut client, "可以", "key").await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
    assert!(orca.is_asking(SESSION));
}

#[tokio::test]
async fn a_message_that_would_become_the_answer_to_a_question_is_not_sent() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.change_summary(SESSION, json!({"awaitsAnswer": true}));
    agent_until(&mut client, |agent| agent["status"] == "blocked").await;

    let reply = send(&mut client, "先做別的", "key").await;

    assert_eq!(
        (&reply["code"], &reply["message"]),
        (&json!("agent_action_refused"), &json!("the agent is waiting for an answer")),
        "{reply}"
    );
    assert_eq!(orca.actions().len(), 0);
}

#[tokio::test]
async fn orca_refusing_a_message_is_a_failure() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.answer_actions(Some(refusal("agent_session_ownership_unknown", "sessionNotAttached")));

    let reply = send(&mut client, "繼續", "key").await;

    assert_eq!(
        (&reply["code"], &reply["message"]),
        (&json!("agent_action_refused"), &json!("拒絕的原因")),
        "{reply}"
    );
}

#[tokio::test]
async fn a_connection_lost_after_sending_is_unproven_and_not_sent_again() {
    let orca = orca_with_a_chat().await;
    let listening = Listening::to(&orca).await;
    orca.answer_actions(Some(Answer::HangsUp));

    assert_eq!(listening.send("key").await, Ok(Outcome::Unproven));
    orca.answer_actions(None);
    assert_eq!(listening.send("key").await, Ok(Outcome::Unproven));

    assert_eq!(orca.actions().len(), 1);
}

#[tokio::test]
async fn each_answer_to_a_message_is_reported_as_far_as_it_proves() {
    let orca = orca_with_a_chat().await;
    let listening = Listening::to(&orca).await;
    let error = |code: &str| Answer::Error(json!({"code": code, "message": "x"}));
    let cases = [
        (submission("accepted", json!({})), Ok(Outcome::Confirmed)),
        (submission("pending", json!({})), Ok(Outcome::Accepted)),
        (submission("rejected", json!({"reason": "agent_busy"})), refused("agent_busy")),
        (submission("rejected", json!({"keptAsQueuedMessageId": "m"})), Ok(Outcome::Accepted)),
        (
            submission("unknown", json!({"reason": "durable_send_submission_missing"})),
            Ok(Outcome::Unproven),
        ),
        (submission("a_state_from_the_future", json!({})), Ok(Outcome::Unproven)),
        (queued("returned"), Ok(Outcome::Accepted)),
        (queued("withdrawn"), refused("the message was withdrawn in Orca")),
        (refusal("agent_session_operation_unknown", "outcomeUnknown"), Ok(Outcome::Unproven)),
        (refusal("agent_session_operation_unknown", "rewindUnconfirmed"), refused("拒絕的原因")),
        (Answer::Result(json!({})), Ok(Outcome::Unproven)),
        (error("invalid_argument"), refused("invalid_argument")),
        (error("internal_error"), Ok(Outcome::Unproven)),
        (
            Answer::Error(json!({"code": "invalid_argument", "message": "x", "data": {"refusal": {"code": "agent_session_operation_unknown"}}})),
            Ok(Outcome::Unproven),
        ),
    ];
    for (index, (answer, expected)) in cases.into_iter().enumerate() {
        orca.answer_actions(Some(answer));
        assert_eq!(listening.send(&format!("key-{index}")).await, expected, "第 {index} 個答案");
    }
}

#[tokio::test]
async fn a_turn_that_ended_before_the_stop_arrived_was_not_stopped() {
    let orca = orca_with_a_chat().await;
    let listening = Listening::to(&orca).await;
    orca.begin_turn(SESSION);
    orca.answer_actions(Some(Answer::Result(
        json!({"ok": true, "replayed": false, "value": {"turnId": "turn-1", "cancelled": false}}),
    )));

    assert_eq!(listening.act(Action::Stop, "key").await, refused("no turn is running"));
}

#[tokio::test]
async fn a_stop_orca_accepted_is_not_confirmed_while_the_turn_still_runs() {
    let orca = orca_with_a_chat().await;
    let listening = Listening::to(&orca).await;
    orca.begin_turn(SESSION);
    orca.ignore_stops();

    assert_eq!(listening.act(Action::Stop, "key").await, Ok(Outcome::Accepted));
}

#[tokio::test]
async fn a_chat_that_changed_its_conversation_receives_nothing() {
    let orca = orca_with_a_chat().await;
    let listening = Listening::to(&orca).await;
    orca.change_row(
        "chat-a",
        json!({"paneKey": "structured-agent-session-session-new:00000000-0000-4000-8000-0000000000bb"}),
    );

    assert_eq!(listening.send("key").await, Err(ActFailure::Changed));
    assert_eq!(listening.act(Action::Stop, "stop").await, Err(ActFailure::Changed));
    assert_eq!(orca.actions().len(), 0);
}

#[tokio::test]
async fn only_what_this_orca_can_do_is_offered() {
    use AgentCapability::{Answer, Attach, Read, Send, Stop};
    for (missing, expected) in [
        ("agent-session.queued-messages.v2", vec![Read, Stop, Answer]),
        ("agent-session.conversation-stop.v1", vec![Read, Send, Answer, Attach]),
        ("agent-session.current-requests.v1", vec![Read, Send, Stop, Attach]),
        ("agent-session.question-answers.v1", vec![Read, Send, Stop, Attach]),
    ] {
        let orca = orca_with_a_chat().await;
        orca.set_status(|status| status["capabilities"].as_array_mut().unwrap().retain(|capability| capability != missing));
        let listening = Listening::to(&orca).await;

        assert_eq!(listening.sessions().await[0].capabilities, expected, "{missing}");
        let action = match missing {
            "agent-session.queued-messages.v2" => message(),
            "agent-session.conversation-stop.v1" => Action::Stop,
            _ => crate::orca_answers::pick("allow"),
        };
        assert_eq!(listening.act(action, "key").await, Err(ActFailure::Unsupported));
        assert_eq!(orca.actions().len(), 0);
    }
}

#[tokio::test]
async fn chats_are_first_listed_with_their_statuses() {
    let orca = orca_with_a_chat().await;

    assert_eq!(Listening::to(&orca).await.first_listed[0].status, AgentStatus::Idle);
}

#[tokio::test]
async fn a_bot_group_member_takes_no_messages() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", "bot-group-member-a");
    let listening = Listening::to(&orca).await;

    assert_eq!(
        listening.sessions().await[0].capabilities,
        [AgentCapability::Read, AgentCapability::Stop, AgentCapability::Answer]
    );
}

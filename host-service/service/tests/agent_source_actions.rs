use crate::support;

use std::sync::Arc;
use std::time::Duration;

use purrdr_host_service::agent_observer::ObserverOptions;
use purrdr_host_service::agent_source::{
    Action, Answer, Outcome, QuestionReply, RequestContent, SourceOption, SourceQuestion, SourceQuestionOption, SourceRequest, SourceSession, Unavailable,
};
use purrdr_host_service::protocol::{AgentCapability, AgentSession, AgentStatus, PermissionOptionSemantic};
use serde_json::{Value, json};
use support::memory_source::{MemorySource, session};
use support::{FakeHerdr, HANG_LIMIT, TestClient, TestHostService, http_request, recorded, start_service_with_agent_sources_and_observer};

const CHAT: &str = "orca:chat-1";
const SESSION: &str = "s-1";

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
        ("agent.prompt", recorded("agent.prompt.ndjson")),
    ])
    .await
}

fn chat() -> SourceSession {
    SourceSession {
        session: Some(AgentSession {
            source: "orca".into(),
            agent: "claude".into(),
            kind: "id".into(),
            value: SESSION.into(),
        }),
        capabilities: vec![AgentCapability::Read, AgentCapability::Send, AgentCapability::Answer, AgentCapability::Stop],
        ..session("chat-1")
    }
}

fn option(id: &str, label: &str, semantic: PermissionOptionSemantic) -> SourceOption {
    SourceOption {
        id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        semantic,
        persistent: false,
        accepts_text: false,
    }
}

fn approval(key: &str, revision: &str, options: Vec<SourceOption>) -> SourceRequest {
    SourceRequest {
        key: key.to_owned(),
        revision: revision.to_owned(),
        content: RequestContent::Permission {
            tool_name: "Bash".to_owned(),
            tool_input_json: json!({"command": "touch secret-file"}).to_string(),
            options,
        },
    }
}

fn claude_options() -> Vec<SourceOption> {
    vec![
        SourceOption {
            description: Some("只有這一次".to_owned()),
            ..option("allow", "Allow", PermissionOptionSemantic::Allow)
        },
        SourceOption {
            persistent: true,
            ..option("allowForSession", "Allow for this session", PermissionOptionSemantic::Allow)
        },
        SourceOption {
            accepts_text: true,
            ..option("deny", "Deny", PermissionOptionSemantic::Deny)
        },
    ]
}

fn codex_options() -> Vec<SourceOption> {
    vec![
        option("accept", "Approve", PermissionOptionSemantic::Allow),
        option("cancel", "Stop", PermissionOptionSemantic::Other),
    ]
}

fn choice(id: &str, label: &str) -> SourceQuestionOption {
    SourceQuestionOption {
        id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        preview: None,
        recommended: false,
    }
}

fn questions() -> SourceRequest {
    SourceRequest {
        key: "ask-1".to_owned(),
        revision: "1".to_owned(),
        content: RequestContent::Question {
            questions: vec![
                SourceQuestion {
                    id: "color".to_owned(),
                    question: "Pick a color".to_owned(),
                    header: Some("Color".to_owned()),
                    options: vec![choice("color:Red", "Red"), choice("color:Blue", "Blue")],
                    multi_select: false,
                    allow_other: false,
                },
                SourceQuestion {
                    id: "sizes".to_owned(),
                    question: "Pick sizes".to_owned(),
                    header: None,
                    options: vec![choice("s", "Small"), choice("l", "Large")],
                    multi_select: true,
                    allow_other: true,
                },
            ],
        },
    }
}

fn asking(request: SourceRequest) -> SourceSession {
    SourceSession {
        status: AgentStatus::Blocked,
        requests: vec![request],
        ..chat()
    }
}

struct Fixture {
    herdr: FakeHerdr,
    orca: Arc<MemorySource>,
    service: TestHostService,
}

impl Fixture {
    async fn start(session: SourceSession) -> Fixture {
        let herdr = herdr().await;
        let orca = MemorySource::new("orca", "Orca", vec![session]);
        let options = ObserverOptions {
            reconnect_initial: Duration::from_millis(20),
            reconnect_maximum: Duration::from_millis(80),
            ..ObserverOptions::default()
        };
        let service = start_service_with_agent_sources_and_observer(herdr.socket.clone(), vec![orca.clone()], options).await;
        service.observer_subscribed().await;
        let fixture = Fixture { herdr, orca, service };
        fixture.listed(|list| agent(list).is_some()).await;
        fixture
    }

    async fn app(&self) -> TestClient {
        self.app_of(None).await
    }

    async fn app_of(&self, token: Option<&str>) -> TestClient {
        let mut client = match token {
            Some(token) => TestClient::connect_with_token(&self.service, Some(token)).await,
            None => TestClient::connect(&self.service).await,
        };
        let welcome = client
            .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true}))
            .await;
        assert_eq!(welcome["type"], "welcome", "{welcome}");
        client
    }

    async fn old_app(&self) -> TestClient {
        let mut client = TestClient::connect(&self.service).await;
        client
            .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0"}))
            .await;
        client
    }

    async fn listed(&self, condition: impl Fn(&Value) -> bool) {
        let mut client = self.app().await;
        let deadline = tokio::time::Instant::now() + HANG_LIMIT;
        while tokio::time::Instant::now() < deadline {
            let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
            if condition(&list) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("清單沒有變成預期的樣子");
    }

    async fn change(&self, session: SourceSession) {
        let status = json!(session.status);
        let capabilities = json!(session.capabilities);
        self.orca.change(session);
        self.listed(|list| agent(list).is_some_and(|agent| agent["status"] == status && agent["capabilities"] == capabilities))
            .await;
    }
}

fn agent(list: &Value) -> Option<&Value> {
    list["agents"].as_array()?.iter().find(|agent| agent["pane_id"] == CHAT)
}

async fn request(client: &mut TestClient, message: Value) -> Value {
    let request_id = message["request_id"].clone();
    client.send(message).await;
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["request_id"] == request_id && reply["type"] != "request.accepted" {
            return reply;
        }
    }
}

async fn pushed(client: &mut TestClient, kind: &str) -> Value {
    loop {
        let message = client.receive_within(HANG_LIMIT).await;
        if message["type"] == kind {
            return message;
        }
    }
}

fn prompt(text: &str) -> Value {
    json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": CHAT, "text": text, "expected_session": SESSION})
}

fn stop() -> Value {
    json!({"type": "agent.stop", "request_id": "stop", "pane_id": CHAT, "target": "turn", "expected_session": SESSION})
}

fn send(text: &str) -> Action {
    Action::Send { text: text.to_owned() }
}

async fn subscribe(client: &mut TestClient) -> Vec<Value> {
    let reply = request(
        client,
        json!({"type": "agent_requests.subscribe", "request_id": "subscribe", "stream_id": "requests", "kinds": ["permission", "question"]}),
    )
    .await;
    assert_eq!(reply["type"], "agent_requests.subscribe.result", "{reply}");
    reply["pending"].as_array().unwrap().clone()
}

async fn pending(client: &mut TestClient) -> Value {
    let pending = subscribe(client).await;
    assert_eq!(pending.len(), 1, "{pending:?}");
    pending[0].clone()
}

fn choose(agent_request: &Value, option_index: i64) -> Value {
    json!({"type": "permission.answer", "request_id": "answer", "agent_request_id": agent_request["agent_request_id"],
           "decision": "claude_option", "option_index": option_index})
}

fn reply_to(agent_request: &Value, answers: Value) -> Value {
    json!({"type": "question.answer", "request_id": "answer", "agent_request_id": agent_request["agent_request_id"], "action": "answer", "answers": answers})
}

fn answered(request: &str, revision: &str, answer: Answer) -> Action {
    Action::Answer {
        request: request.to_owned(),
        revision: revision.to_owned(),
        answer,
    }
}

fn picked(id: &str) -> Answer {
    Answer::Option {
        id: id.to_owned(),
        message: None,
    }
}

#[tokio::test]
async fn a_prompt_and_a_stop_reach_the_source_and_never_herdr() {
    let fixture = Fixture::start(chat()).await;
    let mut client = fixture.app().await;

    let sent = request(&mut client, prompt("繼續做")).await;
    let stopped = request(&mut client, stop()).await;

    assert_eq!(sent, json!({"type": "agent.prompt.result", "request_id": "prompt", "outcome": "confirmed"}));
    assert_eq!(
        stopped,
        json!({"type": "agent.stop.result", "request_id": "stop", "target": "turn", "outcome": "stopped"})
    );
    assert_eq!(fixture.orca.done(), [send("繼續做"), Action::Stop]);
    assert_eq!(fixture.herdr.count("agent.prompt"), 0);
}

#[tokio::test]
async fn an_outcome_the_tool_cannot_prove_is_not_reported_as_confirmed() {
    let fixture = Fixture::start(chat()).await;
    let mut client = fixture.app().await;

    for (outcome, prompted, stopped) in [(Outcome::Accepted, "accepted", "accepted"), (Outcome::Unproven, "unproven", "not_stopped")] {
        fixture.orca.act_with(outcome);
        assert_eq!(request(&mut client, prompt("繼續做")).await["outcome"], prompted);
        assert_eq!(request(&mut client, stop()).await["outcome"], stopped);
    }
}

#[tokio::test]
async fn an_action_the_conversation_does_not_declare_is_refused() {
    let fixture = Fixture::start(SourceSession {
        capabilities: vec![AgentCapability::Read],
        requests: vec![approval("a-1", "1", claude_options())],
        ..chat()
    })
    .await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;
    let queue = json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": "之後", "expected_session": SESSION});

    for action in [prompt("繼續做"), stop(), choose(&asked, 0), queue] {
        assert_eq!(request(&mut client, action.clone()).await["code"], "agent_action_unsupported", "{action}");
    }

    let background = json!({"type": "agent.stop", "request_id": "stop", "pane_id": CHAT, "target": "background"});
    fixture.change(chat()).await;
    assert_eq!(request(&mut client, background).await["code"], "agent_action_unsupported");
    assert_eq!(fixture.orca.done(), []);
}

#[tokio::test]
async fn a_replaced_or_missing_conversation_is_refused() {
    let fixture = Fixture::start(chat()).await;
    let mut client = fixture.app().await;
    let mut replaced = chat();
    replaced.session.as_mut().unwrap().value = "s-2".into();
    replaced.status = AgentStatus::Working;
    fixture.change(replaced).await;
    let elsewhere = |mut message: Value| {
        message["pane_id"] = json!("orca:chat-9");
        message.as_object_mut().unwrap().remove("expected_session");
        message
    };

    for action in [prompt("繼續做"), stop(), elsewhere(prompt("繼續做")), elsewhere(stop())] {
        assert_eq!(request(&mut client, action.clone()).await["code"], "pane_changed", "{action}");
    }
    let mut on_screen = prompt("繼續做");
    on_screen["expected_screen"] = json!("abc");
    assert_eq!(request(&mut client, on_screen).await["code"], "invalid_message");

    assert_eq!(fixture.orca.done(), []);
}

#[tokio::test]
async fn a_source_that_is_down_or_refuses_says_so() {
    let fixture = Fixture::start(chat()).await;
    let mut client = fixture.app().await;

    fixture.orca.refuse("chat is read only");
    let refused = request(&mut client, prompt("繼續做")).await;
    assert_eq!(refused["code"], "agent_action_refused");
    assert_eq!(refused["message"], "chat is read only");

    for down in [true, false] {
        if down {
            fixture.orca.unavailable(Unavailable::NotRunning);
        } else {
            fixture.orca.not_configured();
        }
        fixture.listed(|list| agent(list).is_none_or(|agent| agent["capabilities"] == json!([]))).await;
        assert_eq!(request(&mut client, prompt("繼續做")).await["code"], "agent_source_unavailable");
        assert_eq!(request(&mut client, stop()).await["code"], "agent_source_unavailable");
    }
    assert_eq!(fixture.herdr.count("agent.prompt"), 0);
}

#[tokio::test]
async fn a_resent_prompt_runs_once_even_from_another_connection() {
    let fixture = Fixture::start(chat()).await;
    fixture.orca.act_with(Outcome::Unproven);
    let mut keyed = prompt("只做一次");
    keyed["idempotency_key"] = json!("key-1");

    let first = request(&mut fixture.app().await, keyed.clone()).await;
    let second = request(&mut fixture.app().await, keyed.clone()).await;
    assert_eq!(first["outcome"], "unproven");
    assert_eq!(second, first);
    assert_eq!(fixture.orca.done(), [send("只做一次")]);

    keyed["text"] = json!("換了內容");
    assert_eq!(request(&mut fixture.app().await, keyed).await["code"], "invalid_message");
    assert_eq!(fixture.orca.done().len(), 1);
}

#[tokio::test]
async fn an_approval_shows_the_options_of_the_source_and_the_chosen_one_reaches_it() {
    let fixture = Fixture::start(asking(approval("a-1", "7", claude_options()))).await;
    let mut client = fixture.app().await;

    let asked = pending(&mut client).await;
    assert_eq!(asked["kind"], "permission");
    assert_eq!(asked["pane_id"], CHAT);
    assert_eq!(asked["session_id"], SESSION);
    assert_eq!(asked["source"], "agent_source");
    assert_eq!(asked["permission"]["tool_name"], "Bash");
    assert_eq!(asked["permission"]["tool_input_json"], r#"{"command":"touch secret-file"}"#);
    assert!(asked["permission"]["preview"].is_object(), "{asked}");
    assert_eq!(
        asked["permission"]["options"],
        json!([
            {"index": 0, "suggestion_json": "{}", "label": "Allow", "semantic": "allow", "description": "只有這一次"},
            {"index": 1, "suggestion_json": "{}", "label": "Allow for this session", "semantic": "allow", "persistent": true},
            {"index": 2, "suggestion_json": "{}", "label": "Deny", "semantic": "deny", "accepts_text": true},
        ])
    );

    let mut denied = choose(&asked, 2);
    denied["message"] = json!("  先跑測試 ");
    let reply = request(&mut client, denied).await;
    assert_eq!(
        reply,
        json!({"type": "permission.answer.result", "request_id": "answer", "agent_request_id": asked["agent_request_id"],
               "outcome": "delivered", "message_delivered": true})
    );
    let answer = Answer::Option {
        id: "deny".to_owned(),
        message: Some("先跑測試".to_owned()),
    };
    assert_eq!(fixture.orca.done(), [answered("a-1", "7", answer)]);
}

#[tokio::test]
async fn options_are_never_guessed() {
    let fixture = Fixture::start(asking(approval("a-1", "1", codex_options()))).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;
    assert_eq!(
        asked["permission"]["options"],
        json!([
            {"index": 0, "suggestion_json": "{}", "label": "Approve", "semantic": "allow"},
            {"index": 1, "suggestion_json": "{}", "label": "Stop", "semantic": "other"},
        ])
    );

    for decision in ["allow_once", "deny"] {
        let answer = json!({"type": "permission.answer", "request_id": "answer", "agent_request_id": asked["agent_request_id"], "decision": decision});
        assert_eq!(request(&mut client, answer).await["code"], "invalid_message", "{decision}");
    }
    assert_eq!(request(&mut client, choose(&asked, 2)).await["code"], "invalid_message");
    assert_eq!(request(&mut client, reply_to(&asked, json!([]))).await["code"], "invalid_message");
    assert_eq!(fixture.orca.done(), []);

    let mut with_message = choose(&asked, 1);
    with_message["message"] = json!("不要");
    let stopped = request(&mut client, with_message).await;
    assert_eq!(stopped["message_delivered"], false, "{stopped}");
    assert_eq!(fixture.orca.done(), [answered("a-1", "1", picked("cancel"))]);
}

#[tokio::test]
async fn questions_take_options_and_custom_answers() {
    let fixture = Fixture::start(asking(questions())).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;
    assert_eq!(
        asked["question"],
        json!({"discuss_available": false, "questions": [
            {"question": "Pick a color", "header": "Color", "options": [{"label": "Red"}, {"label": "Blue"}], "multi_select": false, "allow_other": false},
            {"question": "Pick sizes", "options": [{"label": "Small"}, {"label": "Large"}], "multi_select": true},
        ]})
    );

    for wrong in [
        json!([]),
        json!([{"selected": ["Blue"]}]),
        json!([{"selected": ["Blue"]}, {}]),
        json!([{"selected": ["Green"]}, {"selected": ["Small"]}]),
        json!([{"selected": ["Red", "Blue"]}, {"selected": ["Small"]}]),
        json!([{"text": "Purple"}, {"selected": ["Small"]}]),
        json!([{"selected": ["Blue"]}, {"text": "  "}]),
    ] {
        assert_eq!(
            request(&mut client, reply_to(&asked, wrong.clone())).await["code"],
            "invalid_message",
            "{wrong}"
        );
    }
    for action in ["discuss", "cancel"] {
        let mut other = reply_to(&asked, json!([]));
        other["action"] = json!(action);
        assert_eq!(request(&mut client, other).await["code"], "invalid_message", "{action}");
    }
    assert_eq!(fixture.orca.done(), []);

    let reply = request(
        &mut client,
        reply_to(&asked, json!([{"selected": ["Blue"]}, {"selected": ["Large", "Small"], "text": "XL"}])),
    )
    .await;
    assert_eq!(reply["type"], "question.answer.result", "{reply}");
    assert_eq!(reply["outcome"], "adopted");
    let answer = Answer::Questions(vec![
        QuestionReply {
            question: "color".to_owned(),
            options: vec!["color:Blue".to_owned()],
            text: None,
        },
        QuestionReply {
            question: "sizes".to_owned(),
            options: vec!["l".to_owned(), "s".to_owned()],
            text: Some("XL".to_owned()),
        },
    ]);
    assert_eq!(fixture.orca.done(), [answered("ask-1", "1", answer)]);
}

#[tokio::test]
async fn two_options_with_the_same_label_cannot_be_answered_by_label() {
    let mut twins = questions();
    if let RequestContent::Question { questions } = &mut twins.content {
        questions.truncate(1);
        questions[0].options = vec![choice("1", "Same"), choice("2", "Same")];
    }
    let fixture = Fixture::start(asking(twins)).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;

    assert_eq!(
        request(&mut client, reply_to(&asked, json!([{"selected": ["Same"]}]))).await["code"],
        "invalid_message"
    );
    assert_eq!(fixture.orca.done(), []);
}

#[tokio::test]
async fn answers_the_source_cannot_prove_are_reported_as_such() {
    for (outcome, permission, question) in [(Outcome::Accepted, "accepted", "accepted"), (Outcome::Unproven, "unconfirmed", "unconfirmed")] {
        let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
        fixture.orca.act_with(outcome);
        let mut client = fixture.app().await;
        let asked = pending(&mut client).await;
        assert_eq!(request(&mut client, choose(&asked, 0)).await["outcome"], permission);

        let fixture = Fixture::start(asking(questions())).await;
        fixture.orca.act_with(outcome);
        let mut client = fixture.app().await;
        let asked = pending(&mut client).await;
        let reply = reply_to(&asked, json!([{"selected": ["Red"]}, {"selected": ["Small"]}]));
        assert_eq!(request(&mut client, reply).await["outcome"], question);
    }
}

#[tokio::test]
async fn an_answer_given_elsewhere_is_told_apart_from_this_one() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;
    fixture.orca.hold_changes();
    fixture.orca.answer_on_computer("chat-1", "a-1", picked("allowForSession"));

    let reply = request(&mut client, choose(&asked, 2)).await;
    assert_eq!(reply["outcome"], "answered_elsewhere", "{reply}");
    assert_eq!(reply["actual_option"], "Allow for this session");
    assert_eq!(reply.get("message_delivered"), None);
    assert_eq!(fixture.orca.done(), []);

    let fixture = Fixture::start(asking(questions())).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;
    let elsewhere = |options: &[&str], text: Option<&str>, question: &str| QuestionReply {
        question: question.to_owned(),
        options: options.iter().map(|option| (*option).to_owned()).collect(),
        text: text.map(str::to_owned),
    };
    let answer = Answer::Questions(vec![elsewhere(&["color:Red"], None, "color"), elsewhere(&["s", "l"], Some("XL"), "sizes")]);
    fixture.orca.answer_on_computer("chat-1", "ask-1", answer);
    let closed = pushed(&mut client, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], asked["agent_request_id"]);
    assert_eq!(closed["outcome"], "answered_on_terminal");

    let reply = request(&mut client, reply_to(&asked, json!([{"selected": ["Blue"]}, {"selected": ["Small"]}]))).await;
    assert_eq!(reply["outcome"], "answered_elsewhere", "{reply}");
    assert_eq!(
        reply["actual_answers"],
        json!([{"question": "Pick a color", "answer": "Red"}, {"question": "Pick sizes", "answer": "Small, Large, XL"}])
    );
}

#[tokio::test]
async fn a_request_that_changed_or_disappeared_is_not_answered() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let mut client = fixture.app().await;
    let old = pending(&mut client).await;

    fixture.orca.change(asking(approval("a-1", "2", codex_options())));
    assert_eq!(pushed(&mut client, "agent_request.closed").await["agent_request_id"], old["agent_request_id"]);
    let new = pushed(&mut client, "agent_request.opened").await["agent_request"].clone();
    assert_ne!(new["agent_request_id"], old["agent_request_id"]);
    assert_eq!(request(&mut client, choose(&old, 0)).await["code"], "agent_request_changed");

    fixture.orca.withdraw_request("chat-1", "a-1");
    let closed = pushed(&mut client, "agent_request.closed").await;
    assert_eq!(closed["agent_request_id"], new["agent_request_id"]);
    assert_eq!(closed["outcome"], "gone");
    assert_eq!(request(&mut client, choose(&new, 0)).await["code"], "agent_request_unknown");

    let made_up = json!({"agent_request_id": "0".repeat(32)});
    assert_eq!(request(&mut client, choose(&made_up, 0)).await["code"], "agent_request_unknown");
    assert_eq!(fixture.orca.done(), []);
}

#[tokio::test]
async fn an_answer_closes_the_request_everywhere_and_only_the_first_one_counts() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    fixture.orca.hold_changes();
    let mut phone = fixture.app().await;
    let tablet_token = fixture.service.pair_device("平板", false).device_token;
    let mut tablet = fixture.app_of(Some(&tablet_token)).await;
    let asked = pending(&mut phone).await;
    assert_eq!(pending(&mut tablet).await, asked);

    assert_eq!(request(&mut phone, choose(&asked, 0)).await["outcome"], "delivered");
    let closed = pushed(&mut tablet, "agent_request.closed").await;
    assert_eq!(closed["outcome"], "answered");
    fixture.orca.change(SourceSession {
        status: AgentStatus::Working,
        ..asking(approval("a-1", "1", claude_options()))
    });
    fixture.listed(|list| agent(list).unwrap()["status"] == "working").await;
    assert_eq!(subscribe_again(&mut tablet).await, Vec::<Value>::new(), "來源還沒更新清單,答過的不再出現");

    let late = request(&mut tablet, choose(&asked, 2)).await;
    assert_eq!(late["outcome"], "answered_elsewhere");
    assert_eq!(late["actual_option"], "Allow");
    let resent = request(&mut fixture.app().await, choose(&asked, 0)).await;
    assert_eq!(resent["outcome"], "delivered", "同一支裝置重送同一個回答是同一個結果");
    assert_eq!(fixture.orca.done(), [answered("a-1", "1", picked("allow"))]);
}

#[tokio::test]
async fn an_answer_from_a_device_is_announced_as_answered_even_when_the_list_changes_first() {
    for (outcome, answered) in [(Outcome::Confirmed, "delivered"), (Outcome::Unproven, "unconfirmed")] {
        let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
        fixture.orca.act_with(outcome);
        let gate = fixture.orca.hold_results();
        let mut phone = fixture.app().await;
        let mut tablet = fixture.app().await;
        let asked = pending(&mut phone).await;
        pending(&mut tablet).await;

        phone.send(choose(&asked, 0)).await;
        fixture.listed(|_| fixture.orca.done().len() == 1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        gate.notify_one();

        assert_eq!(pushed(&mut tablet, "agent_request.closed").await["outcome"], "answered");
        assert_eq!(pushed(&mut phone, "permission.answer.result").await["outcome"], answered);
    }
}

async fn subscribe_again(client: &mut TestClient) -> Vec<Value> {
    request(
        client,
        json!({"type": "agent_requests.unsubscribe", "request_id": "unsubscribe", "stream_id": "requests"}),
    )
    .await;
    subscribe(client).await
}

#[tokio::test]
async fn requests_are_withdrawn_while_the_source_is_down() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;

    fixture.orca.unavailable(Unavailable::NotRunning);
    assert_eq!(pushed(&mut client, "agent_request.closed").await["outcome"], "gone");
    assert_eq!(request(&mut client, choose(&asked, 0)).await["code"], "agent_source_unavailable");

    fixture.orca.available(vec![asking(approval("a-1", "1", claude_options()))]);
    let again = pushed(&mut client, "agent_request.opened").await["agent_request"].clone();
    assert_eq!(request(&mut client, choose(&again, 0)).await["outcome"], "delivered");
}

#[tokio::test]
async fn an_app_without_the_flag_sees_and_reaches_nothing_of_other_sources() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let mut new = fixture.app().await;
    let asked = pending(&mut new).await;
    let queued = request(
        &mut new,
        json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": "之後", "expected_session": SESSION}),
    )
    .await;
    assert_eq!(queued["type"], "queue.add.result", "{queued}");
    let mut old = fixture.old_app().await;

    assert_eq!(subscribe(&mut old).await, Vec::<Value>::new());
    assert_eq!(
        request(&mut old, json!({"type": "queue.list", "request_id": "list"})).await["queues"],
        json!([])
    );
    assert_eq!(request(&mut old, choose(&asked, 0)).await["code"], "agent_request_unknown");
    for message in [
        prompt("繼續做"),
        stop(),
        json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": "之後", "expected_session": SESSION}),
    ] {
        assert_eq!(request(&mut old, message.clone()).await["code"], "agent_action_unsupported", "{message}");
    }

    let more = json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": "再之後", "expected_session": SESSION});
    request(&mut new, more).await;
    fixture.orca.withdraw_request("chat-1", "a-1");
    pushed(&mut new, "agent_request.closed").await;
    old.send(json!({"type": "queue.list", "request_id": "last"})).await;
    let next = old.receive_within(HANG_LIMIT).await;
    assert_eq!(next["request_id"], "last", "沒帶旗標的收不到其他來源的推送:{next}");
    assert_eq!(fixture.orca.done(), []);
}

#[tokio::test]
async fn messages_that_only_work_on_herdr_panes_never_fall_through_to_herdr() {
    let fixture = Fixture::start(chat()).await;
    let mut client = fixture.app().await;
    let before = fixture.herdr.requests().len();

    for message in [
        json!({"type": "pane.send_keys", "pane_id": CHAT, "keys": ["enter"]}),
        json!({"type": "pane.send_text", "pane_id": CHAT, "text": "y"}),
        json!({"type": "pane.read", "pane_id": CHAT, "source": "visible"}),
        json!({"type": "pane.screen_state", "pane_id": CHAT, "want": ["live_preview"]}),
        json!({"type": "pane.report_presence", "pane_id": CHAT, "seq": 1}),
        json!({"type": "pane.terminal.open", "stream_id": "t", "target": CHAT, "mode": "observe", "columns": 80, "rows": 24}),
        json!({"type": "pane.terminal.replay", "target": CHAT}),
        json!({"type": "agent.controls", "pane_id": CHAT}),
        json!({"type": "agent.controls.switch", "pane_id": CHAT, "control": "model", "value": "opus"}),
        json!({"type": "agent.start", "pane_id": CHAT, "name": "x", "kind": "claude"}),
        json!({"type": "events.subscribe", "stream_id": "e", "subscriptions": [{"event": "pane.agent_status_changed", "pane_id": CHAT}]}),
    ] {
        let mut message = message;
        message["request_id"] = json!("herdr-only");
        assert_eq!(request(&mut client, message.clone()).await["code"], "agent_action_unsupported", "{message}");
    }

    assert_eq!(fixture.herdr.requests().len(), before);
}

#[tokio::test]
async fn read_only_and_pending_devices_can_do_nothing_to_any_source() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let token = fixture.service.pair_device("借出的 iPad", true).device_token;
    let mut read_only = fixture.app_of(Some(&token)).await;
    let asked = pending(&mut read_only).await;

    for action in [
        prompt("繼續做"),
        stop(),
        choose(&asked, 0),
        reply_to(&asked, json!([])),
        json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": "之後", "expected_session": SESSION}),
    ] {
        assert_eq!(request(&mut read_only, action.clone()).await["code"], "read_only_device", "{action}");
    }

    let code = fixture.service.pairing_code(false);
    let (_, paired) = http_request(
        &fixture.service,
        "POST",
        "/v1/pair",
        None,
        Some(json!({"pairing_code": code, "device_name": "新手機", "device_approval": true})),
    )
    .await;
    assert_eq!(paired["approval"]["status"], "pending", "{paired}");
    let mut waiting = TestClient::connect_with_token(&fixture.service, paired["device_token"].as_str()).await;
    assert_eq!(waiting.receive().await["code"], "device_pending_approval");

    assert_eq!(fixture.orca.done(), []);
}

#[tokio::test]
async fn actions_are_audited_by_conversation_without_their_content() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let mut client = fixture.app().await;
    let asked = pending(&mut client).await;
    let mut denied = choose(&asked, 2);
    denied["message"] = json!("秘密理由");
    request(&mut client, denied).await;
    request(&mut client, prompt("秘密訊息")).await;
    request(&mut client, stop()).await;

    let audit = fixture.service.audit_log();
    let writes: Vec<(String, String)> = audit
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "write")
        .map(|event| {
            assert_eq!(event["allowed"], true);
            (event["operation"].as_str().unwrap().to_owned(), event["pane_id"].as_str().unwrap().to_owned())
        })
        .collect();
    assert_eq!(
        writes,
        ["permission.answer", "agent.prompt", "agent.stop"].map(|operation| (operation.to_owned(), CHAT.to_owned()))
    );
    for secret in ["秘密理由", "秘密訊息", "secret-file", "Deny"] {
        assert!(!audit.contains(secret), "稽核紀錄含有 {secret}");
    }
}

#[tokio::test]
async fn the_host_never_answers_a_request_on_its_own() {
    let waiting = || asking(approval("a-1", "1", claude_options()));
    let fixture = Fixture::start(waiting()).await;
    let mut client = fixture.app().await;
    pending(&mut client).await;
    let queued = json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": "y", "expected_session": SESSION});
    request(&mut client, queued).await;

    request(&mut client, prompt("yes")).await;
    request(&mut client, stop()).await;
    fixture.orca.unavailable(Unavailable::NotRunning);
    fixture.listed(|list| agent(list).unwrap()["capabilities"] == json!([])).await;
    fixture.orca.available(vec![waiting()]);
    fixture.listed(|list| agent(list).unwrap()["status"] == "blocked").await;
    for status in [AgentStatus::Working, AgentStatus::Blocked, AgentStatus::Working, AgentStatus::Idle] {
        fixture.change(SourceSession { status, ..waiting() }).await;
    }
    drop(client);
    fixture.listed(|_| fixture.orca.done().len() == 3).await;

    assert_eq!(fixture.orca.done(), [send("yes"), Action::Stop, send("y")]);
}

async fn queue(client: &mut TestClient, text: &str) -> String {
    let reply = request(
        client,
        json!({"type": "queue.add", "request_id": "queue", "pane_id": CHAT, "text": text, "expected_session": SESSION}),
    )
    .await;
    assert_eq!(reply["type"], "queue.add.result", "{reply}");
    reply["item_id"].as_str().unwrap().to_owned()
}

async fn queue_change(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    loop {
        let change = pushed(client, "queue.changed").await;
        if condition(&change) {
            return change;
        }
    }
}

#[tokio::test]
async fn a_queued_prompt_is_sent_when_an_agent_of_another_source_finishes() {
    let working = || SourceSession {
        status: AgentStatus::Working,
        ..chat()
    };
    let fixture = Fixture::start(working()).await;
    let mut client = fixture.app().await;
    let first = queue(&mut client, "跑測試").await;
    queue(&mut client, "再 commit").await;

    fixture.change(asking(approval("a-1", "1", claude_options()))).await;
    fixture.change(chat()).await;
    assert_eq!(fixture.orca.done(), [], "停下來問問題之後的閒置不算做完");

    fixture.change(working()).await;
    fixture.change(chat()).await;
    let sent = queue_change(&mut client, |change| change.get("sent_item_id").is_some()).await;
    assert_eq!(sent["sent_item_id"], first.as_str());
    assert_eq!(sent["queue"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(fixture.orca.done(), [send("跑測試")]);
    assert_eq!(fixture.herdr.count("agent.prompt"), 0);
}

#[tokio::test]
async fn a_queued_prompt_waits_until_the_settings_of_another_source_are_switched() {
    let working = SourceSession {
        status: AgentStatus::Working,
        ..chat()
    };
    let fixture = Fixture::start(working).await;
    let mut client = fixture.app().await;
    queue(&mut client, "跑測試").await;
    let mut switching = TestClient::connect(&fixture.service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "accepts_agent_sources": true, "accepts_agent_source_controls": true});
    switching.request(hello).await;
    let known = |value: &str| json!({"state": "known", "value": value});
    let controls = json!({
        "agent": "claude",
        "model": known("m"),
        "effort": known("medium"),
        "permission_mode": {"state": "unsupported"},
        "permission_mode_options": [],
        "effort_options": ["medium", "high"],
    });
    fixture.orca.manage_controls(serde_json::from_value(controls).unwrap());
    let results = fixture.orca.hold_results();
    let switch = json!({"type": "agent.controls.switch", "request_id": "s1", "pane_id": CHAT, "control": "effort", "value": "high"});
    switching.send(switch).await;
    fixture.listed(|_| !fixture.orca.switched().is_empty()).await;

    fixture.change(chat()).await;
    request(&mut client, json!({"type": "queue.list", "request_id": "list"})).await;
    assert_eq!(fixture.orca.done(), [], "還在切換");

    results.notify_one();
    fixture.listed(|_| !fixture.orca.done().is_empty()).await;
    results.notify_one();
    let sent = queue_change(&mut client, |change| change.get("sent_item_id").is_some()).await;
    assert_eq!(sent["queue"]["items"], json!([]));
    assert_eq!(fixture.orca.done(), [send("跑測試")]);
}

#[tokio::test]
async fn a_queued_prompt_is_posted_to_the_group_when_the_member_finishes() {
    let member = |status| SourceSession {
        status,
        capabilities: vec![AgentCapability::Read, AgentCapability::PostToGroup],
        ..chat()
    };
    let fixture = Fixture::start(member(AgentStatus::Working)).await;
    let mut client = fixture.app().await;
    let queued = queue(&mut client, "跑測試").await;

    fixture.change(member(AgentStatus::Idle)).await;

    let sent = queue_change(&mut client, |change| change.get("sent_item_id").is_some()).await;
    assert_eq!(sent["sent_item_id"], queued.as_str());
    assert_eq!(fixture.orca.done(), [send("跑測試")]);
}

#[tokio::test]
async fn a_queued_prompt_is_sent_when_the_agent_finishes_right_after_waiting() {
    let fixture = Fixture::start(asking(approval("a-1", "1", claude_options()))).await;
    let mut client = fixture.app().await;
    let first = queue(&mut client, "跑測試").await;

    fixture
        .change(SourceSession {
            status: AgentStatus::Done,
            ..chat()
        })
        .await;

    let sent = tokio::time::timeout(HANG_LIMIT, queue_change(&mut client, |change| change.get("sent_item_id").is_some()))
        .await
        .expect("佇列沒有送出");
    assert_eq!(sent["sent_item_id"], first.as_str());
    assert_eq!(fixture.orca.done(), [send("跑測試")]);
}

#[tokio::test]
async fn a_queued_prompt_waits_when_the_conversation_changed_or_delivery_is_unproven() {
    let working = || SourceSession {
        status: AgentStatus::Working,
        ..chat()
    };
    let fixture = Fixture::start(working()).await;
    let mut client = fixture.app().await;
    let first = queue(&mut client, "跑測試").await;
    let mut other = chat();
    other.session.as_mut().unwrap().value = "s-2".into();
    fixture.orca.change(other);
    let paused = queue_change(&mut client, |change| change["queue"].get("paused").is_some()).await;
    assert_eq!(paused["queue"]["paused"], "session_changed");
    assert_eq!(fixture.orca.done(), []);

    fixture.change(working()).await;
    let removed = json!({"type": "queue.remove", "request_id": "remove", "pane_id": CHAT, "item_id": first});
    assert_eq!(request(&mut client, removed).await["type"], "queue.remove.result");
    queue(&mut client, "再 commit").await;
    fixture.orca.act_with(Outcome::Unproven);
    fixture.change(chat()).await;
    let paused = queue_change(&mut client, |change| change["queue"].get("paused").is_some()).await;
    assert_eq!(paused["queue"]["paused"], "unconfirmed");
    assert_eq!(paused["queue"]["items"].as_array().unwrap().len(), 1);

    fixture.change(working()).await;
    fixture.change(chat()).await;
    assert_eq!(fixture.orca.done(), [send("再 commit")], "無法證明送達的不自動重送");
}

#[tokio::test]
async fn a_queued_prompt_for_another_conversation_is_not_accepted() {
    let fixture = Fixture::start(chat()).await;
    let mut client = fixture.app().await;

    for (pane_id, session) in [(CHAT, "s-9"), ("orca:chat-9", SESSION)] {
        let message = json!({"type": "queue.add", "request_id": "queue", "pane_id": pane_id, "text": "之後", "expected_session": session});
        assert_eq!(request(&mut client, message).await["code"], "pane_changed", "{pane_id} {session}");
    }
}

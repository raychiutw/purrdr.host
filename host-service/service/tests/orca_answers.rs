use std::time::Duration;

use purrdr_host_service::agent_source::{ActFailure, ActResult, Action, Answer, Outcome, QuestionReply};
use purrdr_host_service::protocol::{AgentCapability, AgentStatus};
use serde_json::{Value, json};

use crate::orca_actions::{Listening, SESSION, agent_until, app, orca_with_a_chat, refusal, refused, send};
use crate::support::fake_orca::{Answer as OrcaAnswer, FakeOrca, recorded_request};
use crate::support::{HANG_LIMIT, TestClient, http_request};

const ITEM: &str = "orca:claude-prompt%3A1";

fn claude_approval() -> Value {
    item(recorded_request("claude", "approval", 0), ITEM)
}

fn item(mut item: Value, id: &str) -> Value {
    item["itemId"] = json!(id);
    item
}

fn with(mut item: Value, fields: Value) -> Value {
    item["body"].as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    item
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

async fn pending(client: &mut TestClient) -> Vec<Value> {
    let subscribe = json!({"type": "agent_requests.subscribe", "request_id": "subscribe", "stream_id": "requests", "kinds": ["permission", "question"]});
    let reply = request(client, subscribe).await;
    request(
        client,
        json!({"type": "agent_requests.unsubscribe", "request_id": "unsubscribe", "stream_id": "requests"}),
    )
    .await;
    reply["pending"].as_array().unwrap_or_else(|| panic!("{reply}")).clone()
}

async fn asked(client: &mut TestClient) -> Value {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if let Some(asked) = pending(client).await.pop() {
            return asked;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("一直沒有等待回答的請求");
}

fn choose(asked: &Value, option_index: i64) -> Value {
    json!({"type": "permission.answer", "request_id": "answer", "agent_request_id": asked["agent_request_id"],
        "decision": "claude_option", "option_index": option_index})
}

fn reply_to(asked: &Value, answers: Value) -> Value {
    json!({"type": "question.answer", "request_id": "answer", "agent_request_id": asked["agent_request_id"], "action": "answer", "answers": answers})
}

fn answers(orca: &FakeOrca) -> Vec<Value> {
    let answers = ["agentSession.respondToApproval", "agentSession.respondToQuestion"];
    answers
        .iter()
        .flat_map(|method| orca.requests(method))
        .map(|sent| sent["params"].clone())
        .collect()
}

fn is_unanswerable(agent: &Value) -> bool {
    agent["status"] == "blocked" && agent["capabilities"] == json!(["read", "send", "stop", "attach"])
}

pub(crate) fn pick(option: &str) -> Action {
    answer_with(Answer::Option {
        id: option.to_owned(),
        message: None,
    })
}

fn answer_with(answer: Answer) -> Action {
    Action::Answer {
        request: ITEM.to_owned(),
        revision: "1".to_owned(),
        answer,
    }
}

fn elsewhere(option: &str) -> ActResult {
    Err(ActFailure::AnsweredElsewhere(Some(Answer::Option {
        id: option.to_owned(),
        message: None,
    })))
}

#[tokio::test]
async fn how_a_request_ended_in_orca_reaches_every_device() {
    let named = json!({"state": "resolved", "selectedOptionId": "allow", "resolvedByDevice": {"kind": "named", "name": "demo-mac"}});
    for (resolution, outcome) in [(named, "answered_on_terminal"), (json!({"state": "cancelled"}), "gone")] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.ask(SESSION, claude_approval());
        let asked = asked(&mut client).await;
        let subscribe = json!({"type": "agent_requests.subscribe", "request_id": "again", "stream_id": "again", "kinds": ["permission"]});
        request(&mut client, subscribe).await;

        orca.resolve(SESSION, ITEM, resolution);

        let closed = loop {
            let message = client.receive().await;
            if message["type"] == "agent_request.closed" {
                break message;
            }
        };
        assert_eq!((&closed["agent_request_id"], &closed["outcome"]), (&asked["agent_request_id"], &json!(outcome)));
    }
}

#[tokio::test]
async fn an_answer_orca_announces_before_confirming_is_closed_as_answered() {
    let question = item(recorded_request("codex", "question", 0), "orca:codex-prompt%3A1");
    for (item, is_question, delivered) in [(claude_approval(), false, "delivered"), (question, true, "adopted")] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.ask(SESSION, item);
        let asked = asked(&mut client).await;
        let subscribe = json!({"type": "agent_requests.subscribe", "request_id": "again", "stream_id": "again", "kinds": ["permission", "question"]});
        request(&mut client, subscribe).await;
        orca.confirm_answers_after(Duration::from_millis(300));

        let answer = if is_question {
            reply_to(&asked, json!([{"selected": ["紅色"]}]))
        } else {
            choose(&asked, 0)
        };
        client.send(answer).await;

        let (mut closed, mut reply) = (Value::Null, Value::Null);
        while closed.is_null() || reply.is_null() {
            let message = client.receive_within(HANG_LIMIT).await;
            if message["type"] == "agent_request.closed" {
                closed = message;
            } else if message["request_id"] == "answer" && message["type"] != "request.accepted" {
                reply = message;
            }
        }
        assert_eq!(reply["outcome"], delivered, "{reply}");
        assert_eq!(closed["outcome"], "answered", "{closed}");
    }
}

#[tokio::test]
async fn a_claude_approval_is_denied_with_a_reason() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());

    let asked = asked(&mut client).await;
    assert_eq!(asked["permission"]["tool_name"], "Bash");
    let input: Value = serde_json::from_str(asked["permission"]["tool_input_json"].as_str().unwrap()).unwrap();
    assert_eq!(input, json!({"command": "touch seeds.txt", "description": "在目前的資料夾建立 seeds.txt"}));
    assert_eq!(
        asked["permission"]["options"],
        json!([
            {"index": 0, "suggestion_json": "{}", "label": "Allow", "semantic": "allow"},
            {"index": 1, "suggestion_json": "{}", "label": "Allow for this session", "semantic": "allow", "persistent": true},
            {"index": 2, "suggestion_json": "{}", "label": "Deny", "semantic": "deny", "accepts_text": true},
        ])
    );
    let mut denied = choose(&asked, 2);
    denied["message"] = json!("先跑測試");
    let reply = request(&mut client, denied).await;

    assert_eq!((&reply["outcome"], &reply["message_delivered"]), (&json!("delivered"), &json!(true)), "{reply}");
    let sent = &answers(&orca)[0];
    assert_eq!(
        sent["envelope"]["payloadFingerprint"],
        "4ec6c5db966db09a7765c4ed9e7b4b1c652b081e0d7662d164421eda94765270"
    );
    assert_eq!(
        (&sent["itemId"], &sent["expectedRevision"], &sent["optionId"], &sent["feedback"]),
        (&json!(ITEM), &json!(1), &json!("deny"), &json!("先跑測試"))
    );
    let agent = agent_until(&mut client, |agent| agent["status"] == "working").await;
    assert_eq!(agent["capabilities"], json!(["read", "send", "stop", "answer", "attach"]));
    assert_eq!(pending(&mut client).await, Vec::<Value>::new());
}

#[tokio::test]
async fn an_approval_is_allowed_without_words() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let mut allowed = choose(&asked(&mut client).await, 0);
    allowed["message"] = json!("好");

    let reply = request(&mut client, allowed).await;

    assert_eq!(
        (&reply["outcome"], &reply["message_delivered"]),
        (&json!("delivered"), &json!(false)),
        "{reply}"
    );
    let sent = &answers(&orca)[0];
    assert_eq!((&sent["optionId"], sent.get("feedback")), (&json!("allow"), None));
}

#[tokio::test]
async fn codex_stop_is_offered_as_what_it_is() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, recorded_request("codex", "approval", 0));

    let asked = asked(&mut client).await;
    assert_eq!(asked["permission"]["tool_name"], "Bash");
    assert_eq!(asked["permission"]["tool_input_json"], "/bin/zsh -lc 'touch ../weeds.txt .'");
    assert_eq!(
        asked["permission"]["options"],
        json!([
            {"index": 0, "suggestion_json": "{}", "label": "Allow", "semantic": "allow"},
            {"index": 1, "suggestion_json": "{}", "label": "Stop", "semantic": "other"},
        ])
    );

    assert_eq!(request(&mut client, choose(&asked, 1)).await["outcome"], "delivered");
    assert_eq!(answers(&orca)[0]["optionId"], "cancel");
}

#[tokio::test]
async fn what_else_an_approval_grants_is_shown() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    let grant = json!({"title": "Apply file changes?", "description": "Write access: /Users/demo", "decisionReason": "要改設定", "detail": "M config.toml"});
    orca.ask(SESSION, with(recorded_request("codex", "approval", 0), grant));

    let asked = asked(&mut client).await;

    assert_eq!(asked["permission"]["tool_name"], "apply_patch");
    let detail = "Write access: /Users/demo\n\n要改設定\n\nM config.toml";
    assert_eq!(asked["permission"]["tool_input_json"], detail);
    assert_eq!(asked["permission"]["preview"], json!({"state": "found", "kind": "raw", "text": detail}));
}

#[tokio::test]
async fn an_approval_without_a_known_tool_keeps_its_own_title() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(
        SESSION,
        with(recorded_request("codex", "approval", 0), json!({"title": "Allow this tool call?"})),
    );

    assert_eq!(asked(&mut client).await["permission"]["tool_name"], "Allow this tool call?");
}

#[tokio::test]
async fn a_plan_is_shown_whole() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    let plan = "步驟\n".repeat(3000);
    let detail = format!("{}…", plan.chars().take(4000).collect::<String>());
    let fields = json!({"title": "Review proposed plan", "toolName": null, "detail": detail, "subject": {"kind": "plan", "text": plan}});
    orca.ask(SESSION, with(claude_approval(), fields));

    let asked = asked(&mut client).await;

    assert_eq!(asked["permission"]["tool_name"], "ExitPlanMode");
    let input: Value = serde_json::from_str(asked["permission"]["tool_input_json"].as_str().unwrap()).unwrap();
    assert_eq!(input, json!({"plan": plan}));
}

#[tokio::test]
async fn a_question_takes_an_option_or_custom_text() {
    for (answer, sent_answer, fingerprint) in [
        (
            json!([{"selected": ["藍色"]}]),
            json!([{"questionId": "color", "optionIds": ["color:藍色"]}]),
            "e24400a4c66ab73cb2b2cf4ba6392659e8500010d4a5368681d5d65408a93e4e",
        ),
        (
            json!([{"text": "紫色"}]),
            json!([{"questionId": "color", "optionIds": [], "other": "紫色"}]),
            "a94eaa9405e27911f551078d2b078515d52ef8464ba19c9970e738e8d7224128",
        ),
    ] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.ask(SESSION, item(recorded_request("codex", "question", 0), "orca:codex-prompt%3A1"));

        let asked = asked(&mut client).await;
        assert_eq!(
            asked["question"]["questions"],
            json!([{"question": "選哪個顏色", "multi_select": false,
                "options": [{"label": "紅色", "description": "選紅色。"}, {"label": "藍色", "description": "選藍色。"}]}])
        );
        let reply = request(&mut client, reply_to(&asked, answer)).await;

        assert_eq!(reply["outcome"], "adopted", "{reply}");
        let sent = &answers(&orca)[0];
        assert_eq!(sent["answers"], sent_answer);
        assert_eq!(sent["envelope"]["payloadFingerprint"], fingerprint);
    }
}

#[tokio::test]
async fn every_question_of_a_group_is_answered_at_once() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    let mut item = recorded_request("claude", "question", 0);
    let mut second = item["body"]["questions"][0].clone();
    second["id"] = json!("q2");
    second["multiSelect"] = json!(true);
    second["options"] = json!([{"id": "q2:choice-1", "label": "小"}, {"id": "q2:choice-2", "label": "大"}]);
    item["body"]["questions"].as_array_mut().unwrap().push(second);
    orca.ask(SESSION, item);

    let asked = asked(&mut client).await;
    let reply = request(
        &mut client,
        reply_to(&asked, json!([{"selected": ["紅色"]}, {"selected": ["小", "大"], "text": "特大"}])),
    )
    .await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    assert_eq!(
        answers(&orca)[0]["answers"],
        json!([{"questionId": "q1", "optionIds": ["q1:choice-1"]}, {"questionId": "q2", "optionIds": ["q2:choice-1", "q2:choice-2"], "other": "特大"}])
    );
}

#[tokio::test]
async fn an_approval_a_subagent_asks_for_is_answered_in_its_chat() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    let mut item = claude_approval();
    item["agentId"] = json!("subagent-1");
    orca.ask(SESSION, item);
    orca.change_summary(SESSION, json!({"status": "working", "children": [{"kind": "agent", "state": "waiting"}]}));

    let asked = asked(&mut client).await;

    assert_eq!(request(&mut client, choose(&asked, 0)).await["outcome"], "delivered");
}

#[tokio::test]
async fn what_cannot_be_shown_in_full_is_left_to_orca() {
    let long = format!("{{\"command\": \"{}…", "x".repeat(4000));
    let codex = || recorded_request("codex", "approval", 0);
    let question = || recorded_request("codex", "question", 0);
    let same_labels = json!([{"id": "a", "label": "紅色"}, {"id": "b", "label": "紅色"}]);
    let mut shortened = claude_approval();
    shortened["shortened"] = json!(true);
    let cases = [
        ("Claude 截短的內容", with(claude_approval(), json!({"detail": long}))),
        (
            "Orca 截短的內容",
            with(codex(), json!({"detail": "rm -rf\n[Orca: output truncated — 200000 bytes total, digest 0]"})),
        ),
        ("縮短的項目", shortened),
        ("沒有內容", with(codex(), json!({"detail": null}))),
        ("要開網頁", with(codex(), json!({"subject": {"kind": "url", "url": "https://example.com"}}))),
        ("不認得的對象", with(codex(), json!({"subject": {"kind": "from-the-future"}}))),
        ("沒有選項", with(codex(), json!({"options": []}))),
        ("分不出來的選項", with(question(), json!({"options": same_labels}))),
        ("預填的答案", with(question(), json!({"freeTextInput": {"initialValue": "main"}}))),
        ("沒辦法回答的提問", with(question(), json!({"options": [], "freeTextQuestionId": null}))),
    ];
    for (name, item) in cases {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.ask(SESSION, item);

        agent_until(&mut client, is_unanswerable).await;
        assert_eq!(pending(&mut client).await, Vec::<Value>::new(), "{name}");
    }
}

#[tokio::test]
async fn a_question_codex_does_not_wait_for_is_answered_within_the_turn() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask_without_stopping(SESSION, json!([{"title": "選哪個\n顏色?", "options": ["紅色", "藍色"]}, {"title": "名稱?"}]));

    let asked = asked(&mut client).await;
    assert_eq!(
        asked["question"]["questions"],
        json!([{"question": "選哪個\n顏色?", "multi_select": false, "options": [{"label": "紅色"}, {"label": "藍色"}]},
            {"question": "名稱?", "multi_select": false, "options": []}])
    );
    let reply = request(&mut client, reply_to(&asked, json!([{"selected": ["藍色"]}, {"text": "種子"}]))).await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    let sent = &orca.requests("agentSession.send")[0]["params"];
    assert_eq!(
        sent["body"]["blocks"],
        json!([{"type": "text", "text": "> 選哪個 顏色?\n\n藍色\n\n> 名稱?\n\n種子"}])
    );
    assert_eq!(sent.get("delivery"), None, "排進佇列的回答要等這一輪結束,Codex 收不到");
    agent_until(&mut client, |agent| agent["status"] == "working").await;
    assert_eq!(pending(&mut client).await, Vec::<Value>::new());
}

#[tokio::test]
async fn an_answer_codex_has_not_taken_yet_is_only_accepted() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask_without_stopping(SESSION, json!([{"title": "名稱?"}]));
    let asked = asked(&mut client).await;
    orca.hold_steers();

    let reply = request(&mut client, reply_to(&asked, json!([{"text": "種子"}]))).await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
}

fn answer(request: String, revision: &str) -> Action {
    Action::Answer {
        request,
        revision: revision.to_owned(),
        answer: Answer::Questions(vec![QuestionReply {
            question: "0".to_owned(),
            options: Vec::new(),
            text: Some("種子".to_owned()),
        }]),
    }
}

#[tokio::test]
async fn a_question_already_answered_with_a_message_is_not_answered_again() {
    let elsewhere = Err(ActFailure::AnsweredElsewhere(None));
    for (state, result) in [("accepted", elsewhere.clone()), ("pending", elsewhere), ("rejected", Ok(Outcome::Confirmed))] {
        let orca = orca_with_a_chat().await;
        let listening = Listening::to(&orca).await;
        orca.send_from_orca(SESSION, "accepted");
        let id = orca.ask_without_stopping(SESSION, json!([{"title": "名稱?"}]));
        listening.requests_until(|requests| requests.iter().any(|request| request.key == id)).await;
        orca.send_from_orca(SESSION, state);

        assert_eq!(listening.act(answer(id, "1"), "late").await, result, "{state}");
        assert_eq!(orca.actions().len(), usize::from(result.is_ok()), "{state}");
    }
}

#[tokio::test]
async fn an_answer_to_a_question_that_moved_on_is_not_sent() {
    let ask = json!([{"title": "名稱?"}]);
    let orca = orca_with_a_chat().await;
    let listening = Listening::to(&orca).await;
    let id = orca.ask_without_stopping(SESSION, ask);
    listening.requests_until(|requests| requests.iter().any(|request| request.key == id)).await;

    assert_eq!(listening.act(answer(id.clone(), "0"), "stale").await, Err(ActFailure::Changed));
    orca.change_summary(SESSION, json!({"awaitsAnswer": null, "awaitsQuestion": null}));
    listening.requests_until(<[_]>::is_empty).await;
    assert_eq!(listening.act(answer(id, "1"), "gone").await, Err(ActFailure::Gone));
    assert_eq!(orca.actions().len(), 0);
}

#[tokio::test]
async fn a_question_codex_does_not_wait_for_that_cannot_be_shown_in_full_is_left_to_orca() {
    let five: Vec<Value> = (1..=5).map(|number| json!({"title": format!("第 {number} 題")})).collect();
    for questions in [
        json!([]),
        json!(five),
        json!([{"options": ["紅色"]}]),
        json!([{"title": "選哪個?", "options": ["紅色", "紅色"]}]),
        json!([{"title": "選哪個?", "options": [{"label": "紅色"}]}]),
        json!([{"title": "選哪個? [Orca: output truncated — 200000 bytes total, digest 0]"}]),
    ] {
        let orca = orca_with_a_chat().await;
        let (_service, mut client) = app(&orca).await;
        orca.ask_without_stopping(SESSION, questions.clone());

        agent_until(&mut client, is_unanswerable).await;
        assert_eq!(pending(&mut client).await, Vec::<Value>::new(), "{questions}");
    }
}

#[tokio::test]
async fn an_approval_is_still_shown_when_the_question_beside_it_cannot_be_read() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.refuse(Some("agentSession.item"));
    orca.ask_without_stopping(SESSION, json!([{"title": "名稱?"}]));
    orca.ask(SESSION, claude_approval());

    assert_eq!(asked(&mut client).await["kind"], "permission");
}

#[tokio::test]
async fn a_question_in_a_bot_group_is_left_to_orca() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", "bot-group-member-a");
    let (_service, mut client) = app(&orca).await;
    orca.ask_without_stopping("bot-group-member-a", json!([{"title": "名稱?"}]));

    agent_until(&mut client, |agent| {
        agent["status"] == "blocked" && agent["capabilities"] == json!(["read", "stop"])
    })
    .await;
    assert_eq!(pending(&mut client).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_question_only_a_message_answers_is_left_to_orca() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.change_summary(SESSION, json!({"awaitsAnswer": true}));

    agent_until(&mut client, is_unanswerable).await;
    orca.change_summary(SESSION, json!({"awaitsAnswer": false}));
    agent_until(&mut client, |agent| {
        agent["capabilities"] == json!(["read", "send", "stop", "answer", "attach"])
    })
    .await;
}

#[tokio::test]
async fn an_orca_without_answers_still_says_the_agent_is_waiting() {
    let orca = orca_with_a_chat().await;
    orca.set_status(|status| {
        let capabilities = status["capabilities"].as_array_mut().unwrap();
        capabilities.retain(|capability| capability != "agent-session.current-requests.v1");
    });
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());

    agent_until(&mut client, is_unanswerable).await;
    assert_eq!(orca.requests("agentSession.currentRequests").len(), 0);
}

#[tokio::test]
async fn requests_that_cannot_be_read_are_left_to_orca() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.refuse(Some("agentSession.currentRequests"));
    orca.ask(SESSION, claude_approval());

    agent_until(&mut client, is_unanswerable).await;
    orca.refuse(None);
    asked(&mut client).await;
}

#[tokio::test]
async fn an_orca_that_takes_no_answers_from_this_pairing_is_not_offered_them_again() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let asked = asked(&mut client).await;
    orca.refuse(Some("agentSession.respondToApproval"));

    let reply = request(&mut client, choose(&asked, 0)).await;

    assert_eq!(reply["code"], "agent_action_unsupported", "{reply}");
    agent_until(&mut client, is_unanswerable).await;
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while !pending(&mut client).await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "請求一直沒有結束");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(send(&mut client, "還在嗎", "key").await["outcome"], "accepted");
}

#[tokio::test]
async fn the_next_request_is_shown_even_when_the_status_stays_the_same() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let first = asked(&mut client).await;
    orca.write_item(SESSION, item(recorded_request("codex", "approval", 1), "orca:codex-prompt%3A2"));

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let pending = pending(&mut client).await;
        if pending.len() == 2 {
            assert_eq!(pending[0]["agent_request_id"], first["agent_request_id"]);
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("沒有看到下一個請求");
}

async fn listening_to(orca: &FakeOrca) -> Listening {
    orca.ask(SESSION, claude_approval());
    Listening::to(orca).await
}

#[tokio::test]
async fn what_happened_in_orca_just_before_the_answer_arrived_wins() {
    let resolved = |option: &str| json!({"state": "resolved", "selectedOptionId": option, "resolvedByDevice": {"kind": "named", "name": "demo-mac"}});
    for (first, expected) in [
        (resolved("deny"), elsewhere("deny")),
        (resolved("allow"), elsewhere("allow")),
        (json!({"state": "cancelled"}), Err(ActFailure::Gone)),
        (json!({}), Err(ActFailure::Changed)),
    ] {
        let orca = orca_with_a_chat().await;
        let listening = listening_to(&orca).await;
        orca.resolve_before_the_next_answer(ITEM, first.clone());

        assert_eq!(listening.act(pick("allow"), "key").await, expected, "{first}");
    }
}

#[tokio::test]
async fn the_app_learns_what_was_already_answered_in_orca() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let asked = asked(&mut client).await;
    let resolution = json!({"state": "resolved", "selectedOptionId": "deny", "resolvedByDevice": {"kind": "named", "name": "demo-mac"}});
    orca.resolve(SESSION, ITEM, resolution);
    agent_until(&mut client, |agent| agent["status"] == "working").await;

    let reply = request(&mut client, choose(&asked, 0)).await;

    assert_eq!(
        (&reply["outcome"], &reply["actual_option"]),
        (&json!("answered_elsewhere"), &json!("Deny")),
        "{reply}"
    );
    assert_eq!(answers(&orca), Vec::<Value>::new());
}

#[tokio::test]
async fn each_reply_to_an_answer_is_reported_as_far_as_it_proves() {
    let error = |code: &str| OrcaAnswer::Error(json!({"code": code, "message": "x"}));
    let cases = [
        (refusal("agent_session_operation_unknown", "outcomeUnknown"), Ok(Outcome::Unproven)),
        (refusal("agent_session_operation_invalid", "promptGone"), Err(ActFailure::Gone)),
        (refusal("agent_session_operation_invalid", "promptOwnerEnded"), Err(ActFailure::Gone)),
        (refusal("agent_session_operation_invalid", "optionRejected"), refused("拒絕的原因")),
        (refusal("agent_session_ownership_unknown", "sessionNotAttached"), refused("拒絕的原因")),
        (error("internal_error"), Ok(Outcome::Unproven)),
        (error("unauthorized"), refused("unauthorized")),
        (error("invalid_argument"), Err(ActFailure::Unsupported)),
        (error("method_not_found"), Err(ActFailure::Unsupported)),
        (OrcaAnswer::Result(json!({})), Ok(Outcome::Unproven)),
        (OrcaAnswer::HangsUp, Ok(Outcome::Unproven)),
    ];
    for (index, (reply, expected)) in cases.into_iter().enumerate() {
        let orca = orca_with_a_chat().await;
        let listening = listening_to(&orca).await;
        orca.answer_actions(Some(reply));

        assert_eq!(listening.act(pick("allow"), "key").await, expected, "第 {index} 個答案");
    }
}

#[tokio::test]
async fn an_answer_orca_could_not_hand_to_the_agent_is_not_a_success() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    orca.lose_answers(SESSION);
    let asked = asked(&mut client).await;

    let reply = request(&mut client, choose(&asked, 0)).await;

    assert_eq!(reply["outcome"], "unconfirmed", "{reply}");
}

#[tokio::test]
async fn an_answer_that_does_not_fit_never_leaves_the_host() {
    let orca = orca_with_a_chat().await;
    let listening = listening_to(&orca).await;
    let words_with_allow = Answer::Option {
        id: "allow".to_owned(),
        message: Some("好".to_owned()),
    };

    for (index, action) in [pick("nothing"), answer_with(words_with_allow), answer_with(Answer::Questions(Vec::new()))]
        .into_iter()
        .enumerate()
    {
        let result = listening.act(action, &format!("key-{index}")).await;
        assert_eq!(result, refused("the answer does not fit this request"), "第 {index} 個答案");
    }
    assert_eq!(answers(&orca), Vec::<Value>::new());
}

#[tokio::test]
async fn an_answer_sent_again_after_a_lost_connection_reaches_neither_it_nor_the_next_request_twice() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let asked = asked(&mut client).await;
    orca.answer_actions(Some(OrcaAnswer::HangsUp));

    let lost = request(&mut client, choose(&asked, 0)).await;
    assert_eq!(lost["outcome"], "unconfirmed", "{lost}");
    orca.answer_actions(None);
    orca.ask(SESSION, item(recorded_request("claude", "approval", 1), "orca:claude-prompt%3A2"));
    agent_until(&mut client, |agent| agent["status"] == "blocked").await;
    let again = request(&mut client, choose(&asked, 0)).await;

    assert_eq!(
        (&again["outcome"], &again["actual_option"]),
        (&json!("answered_elsewhere"), &json!("Allow")),
        "{again}"
    );
    assert_eq!(answers(&orca).len(), 1);
    assert!(orca.is_asking(SESSION));
}

#[tokio::test]
async fn the_same_answer_twice_is_given_once() {
    let orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let asked = asked(&mut client).await;

    for _ in 0..2 {
        assert_eq!(request(&mut client, choose(&asked, 0)).await["outcome"], "delivered");
    }
    assert_eq!(answers(&orca).len(), 1);
}

#[tokio::test]
async fn only_an_approved_device_that_may_write_can_answer_and_it_is_audited() {
    let orca = orca_with_a_chat().await;
    let (service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    let asked = asked(&mut client).await;

    let token = service.pair_device("借出的 iPad", true).device_token;
    let mut read_only = TestClient::connect_with_token(&service, Some(&token)).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true});
    request(&mut read_only, hello).await;
    assert_eq!(request(&mut read_only, choose(&asked, 0)).await["code"], "read_only_device");

    let code = service.pairing_code(false);
    let pair = json!({"pairing_code": code, "device_name": "新手機", "device_approval": true});
    let (_, paired) = http_request(&service, "POST", "/v1/pair", None, Some(pair)).await;
    let mut waiting = TestClient::connect_with_token(&service, paired["device_token"].as_str()).await;
    assert_eq!(waiting.receive().await["code"], "device_pending_approval");
    assert_eq!(answers(&orca), Vec::<Value>::new());

    let mut denied = choose(&asked, 2);
    denied["message"] = json!("秘密理由");
    assert_eq!(request(&mut client, denied).await["outcome"], "delivered");

    let audit = service.audit_log();
    let answered: Vec<Value> = audit
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["operation"] == "permission.answer")
        .collect();
    let allowed: Vec<&Value> = answered.iter().filter(|event| event["allowed"] == true).collect();
    assert_eq!(allowed.len(), 1, "{audit}");
    assert_eq!(allowed[0]["pane_id"], "orca:chat-a");
    assert!(allowed[0]["device_id"].is_string(), "{audit}");
    for secret in ["秘密理由", "seeds.txt", "deny"] {
        assert!(!audit.contains(secret), "稽核紀錄含有 {secret}");
    }
}

#[tokio::test]
async fn nothing_but_an_answer_from_the_app_answers_orca() {
    let mut orca = orca_with_a_chat().await;
    let (_service, mut client) = app(&orca).await;
    orca.ask(SESSION, claude_approval());
    asked(&mut client).await;

    send(&mut client, "yes", "key").await;
    let queued = json!({"type": "queue.add", "request_id": "queue", "pane_id": "orca:chat-a", "text": "y", "expected_session": SESSION});
    request(&mut client, queued).await;
    orca.stop().await;
    agent_until(&mut client, |agent| agent["capabilities"] == json!([])).await;
    orca.listen().await;
    asked(&mut client).await;
    for status in ["working", "attention", "idle", "attention"] {
        orca.change_summary(SESSION, json!({ "status": status }));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(client);
    tokio::time::sleep(Duration::from_secs(4)).await;

    assert_eq!(answers(&orca), Vec::<Value>::new());
    assert!(orca.is_asking(SESSION));
}

#[tokio::test]
async fn a_waiting_chat_lists_its_requests_with_what_it_can_do() {
    let orca = orca_with_a_chat().await;
    let listening = listening_to(&orca).await;

    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let session = listening.sessions().await.remove(0);
        if let Some(request) = session.requests.first() {
            assert_eq!(session.status, AgentStatus::Blocked);
            assert!(session.capabilities.contains(&AgentCapability::Answer));
            assert_eq!((request.key.as_str(), request.revision.as_str()), (ITEM, "1"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("沒有等待中的請求");
}

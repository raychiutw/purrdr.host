//! Bot「需要你」項目上的問題(raychiutw/purrdr.host#627):轉成現有的提問送給 app,答案以項目回覆送回 Orca。

use std::time::Duration;

use serde_json::{Value, json};

use crate::orca_actions::{SESSION, app, pane_until};
use crate::support::fake_orca::{FakeOrca, recorded_request};
use crate::support::{HANG_LIMIT, TestClient};

const ROSE: &str = "00000000-0000-4000-8000-0000000000c1";
const PANE: &str = "orca:chat-a";

async fn bot_chat() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.add_bot("Rose", ROSE);
    orca.open_folder_chat("chat-a", SESSION, ROSE);
    orca
}

fn merge_or_wait() -> Value {
    json!([{ "question": "Merge without the review?", "replies": [
        { "label": "Merge now", "recommended": false },
        { "label": "Wait for Monday", "detail": "The reviewer is back then.", "recommended": true },
    ] }])
}

fn two_decisions() -> Value {
    json!([
        { "question": "**Merge** `now`?", "replies": [{ "label": "Yes", "recommended": true }, { "label": "No", "recommended": false }] },
        { "question": "Which tests?", "multi": true, "replies": [{ "label": "unit", "recommended": false }, { "label": "e2e", "recommended": false }] },
    ])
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
    let unsubscribe = json!({"type": "agent_requests.unsubscribe", "request_id": "unsubscribe", "stream_id": "requests"});
    request(client, unsubscribe).await;
    reply["pending"].as_array().unwrap_or_else(|| panic!("{reply}")).clone()
}

async fn pending_until(client: &mut TestClient, condition: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        seen = pending(client).await;
        if condition(&seen) {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("等待中的請求沒有變成預期的樣子:{seen:?}");
}

async fn asked(client: &mut TestClient) -> Value {
    pending_until(client, |pending| !pending.is_empty()).await.remove(0)
}

fn reply_to(asked: &Value, answers: Value) -> Value {
    json!({"type": "question.answer", "request_id": "answer", "agent_request_id": asked["agent_request_id"], "action": "answer", "answers": answers})
}

/// 訂閱後做一件事,回傳收到的結束通知。
async fn closed_after(client: &mut TestClient, change: impl FnOnce()) -> Value {
    let subscribe = json!({"type": "agent_requests.subscribe", "request_id": "watch", "stream_id": "watch", "kinds": ["question"]});
    request(client, subscribe).await;
    change();
    // 整體也要有逾時:其他訊息一直來的話,單則的逾時永遠不會到。
    tokio::time::timeout(HANG_LIMIT, async {
        loop {
            let message = client.receive_within(HANG_LIMIT).await;
            if message["type"] == "agent_request.closed" {
                return message;
            }
        }
    })
    .await
    .expect("提問沒有收回")
}

#[tokio::test]
async fn a_question_on_a_needs_you_item_reaches_the_app() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;

    let asked = asked(&mut client).await;

    assert_eq!((&asked["kind"], &asked["pane_id"]), (&json!("question"), &json!(PANE)), "{asked}");
    assert_eq!(
        asked["question"]["questions"],
        json!([{ "question": "Merge without the review?", "header": "#1 Release 1.2", "multi_select": false, "options": [
            { "label": "Merge now" },
            { "label": "Wait for Monday", "description": "The reviewer is back then.", "recommended": true },
        ] }])
    );
    pane_until(&mut client, PANE, |agent| agent["status"] == "blocked").await;
}

#[tokio::test]
async fn an_option_answers_the_item_and_the_question_is_withdrawn() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    let reply = request(&mut client, reply_to(&asked, json!([{"selected": ["Merge now"]}]))).await;

    assert_eq!(reply["outcome"], "adopted", "{reply}");
    let sent = &orca.item_comments()[0];
    assert_eq!(
        (&sent["botId"], &sent["item"], &sent["text"], &sent["questionId"]),
        (&json!("bot-Rose"), &json!("item-1"), &json!("Merge now"), &json!("e1"))
    );
    assert!(sent["requestId"].is_string(), "{sent}");
    assert!(pending(&mut client).await.is_empty());
    pane_until(&mut client, PANE, |agent| agent["status"] == "idle").await;
}

#[tokio::test]
async fn custom_text_answers_a_single_question() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    request(&mut client, reply_to(&asked, json!([{"text": "Ask Sam first"}]))).await;

    assert_eq!(orca.item_comments()[0]["text"], "Ask Sam first");
}

#[tokio::test]
async fn every_decision_is_sent_and_each_answer_names_its_question() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", two_decisions());
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;
    let questions = asked["question"]["questions"].as_array().unwrap();
    assert_eq!((questions.len(), &questions[1]["multi_select"]), (2, &json!(true)), "{asked}");

    let answers = json!([{"selected": ["Yes"]}, {"selected": ["unit", "e2e"], "text": "also\nlint"}]);
    request(&mut client, reply_to(&asked, answers)).await;

    assert_eq!(orca.item_comments()[0]["text"], "Merge now? → Yes\nWhich tests? → unit, e2e, also lint");
}

#[tokio::test]
async fn a_question_answered_or_dropped_elsewhere_is_withdrawn() {
    type End = fn(&FakeOrca);
    let endings: [(&str, End); 3] = [
        ("answered_on_terminal", |orca| orca.comment_elsewhere("item-1", "Merge now")),
        ("gone", |orca| orca.change_item("item-1", |item| item["status"] = json!("done"))),
        ("gone", |orca| {
            orca.change_item("item-1", |item| item["snoozedUntil"] = json!(4_000_000_000_000_u64))
        }),
    ];
    for (outcome, end) in endings {
        let orca = bot_chat().await;
        orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
        let (_service, mut client) = app(&orca).await;
        let asked = asked(&mut client).await;

        let closed = closed_after(&mut client, || end(&orca)).await;

        assert_eq!((&closed["agent_request_id"], &closed["outcome"]), (&asked["agent_request_id"], &json!(outcome)));
        pane_until(&mut client, PANE, |agent| agent["status"] == "idle").await;
    }
}

#[tokio::test]
async fn a_replaced_question_takes_the_place_of_the_old_one() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    let first = asked(&mut client).await;

    orca.put_item_question("item-1", "Rose", "chat-a", "e7", two_decisions());

    let now = pending_until(&mut client, |pending| {
        pending.len() == 1 && pending[0]["agent_request_id"] != first["agent_request_id"]
    })
    .await;
    assert_eq!(now[0]["question"]["questions"].as_array().unwrap().len(), 2);
    let reply = request(&mut client, reply_to(&first, json!([{"selected": ["Merge now"]}]))).await;
    assert_ne!(reply["outcome"], "adopted", "{reply}");
    assert!(orca.item_comments().is_empty());
}

#[tokio::test]
async fn a_chat_question_and_an_item_question_are_both_answerable() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    orca.ask(SESSION, recorded_request("codex", "question", 0));
    let (_service, mut client) = app(&orca).await;
    let both = pending_until(&mut client, |pending| pending.len() == 2).await;
    let of = |question: &str| {
        both.iter()
            .find(|asked| asked["question"]["questions"][0]["question"] == question)
            .unwrap()
            .clone()
    };

    request(&mut client, reply_to(&of("Merge without the review?"), json!([{"selected": ["Merge now"]}]))).await;
    let mut chat_answer = reply_to(&of("選哪個顏色"), json!([{"selected": ["紅色"]}]));
    chat_answer["request_id"] = json!("chat-answer");
    request(&mut client, chat_answer).await;

    assert_eq!(orca.item_comments().len(), 1);
    assert_eq!(orca.requests("agentSession.respondToQuestion").len(), 1);
}

/// Orca 一時讀不到項目,提問不能收掉又重開(重開會再推播一次)。
#[tokio::test]
async fn a_failed_item_read_keeps_the_question() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    let first = asked(&mut client).await;
    let read = orca.requests("bots.items.owner.list").len();

    orca.refuse_with("bots.items.owner.list", "runtime_error");
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while orca.requests("bots.items.owner.list").len() < read + 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let now = pending(&mut client).await;
    assert_eq!(now.len(), 1, "{now:?}");
    assert_eq!(now[0]["agent_request_id"], first["agent_request_id"]);
}

/// 按下回答時項目剛好被延後:延後結束後同一題要能再回答。
#[tokio::test]
async fn a_question_snoozed_as_it_is_answered_comes_back() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;

    orca.change_item("item-1", |item| item["snoozedUntil"] = json!(4_000_000_000_000_u64));
    let reply = request(&mut client, reply_to(&asked, json!([{"selected": ["Merge now"]}]))).await;
    assert_ne!(reply["outcome"], "adopted", "{reply}");
    pending_until(&mut client, |pending| pending.is_empty()).await;
    orca.change_item("item-1", |item| item["snoozedUntil"] = Value::Null);

    pending_until(&mut client, |pending| pending.len() == 1).await;
    assert!(orca.item_comments().is_empty());
}

#[tokio::test]
async fn an_unknown_result_is_reported_and_not_resent() {
    let orca = bot_chat().await;
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    let asked = asked(&mut client).await;
    orca.refuse_with("bots.items.owner.comment", "runtime_error");

    let reply = request(&mut client, reply_to(&asked, json!([{"selected": ["Merge now"]}]))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(reply["outcome"], "unconfirmed", "{reply}");
    assert_eq!(orca.requests("bots.items.owner.comment").len(), 1);
}

/// 主機送出前核對過,之後 Orca 仍可能回「問題換了」或「項目關了」:不能當成已回答。
#[tokio::test]
async fn an_answer_orca_refuses_is_not_reported_as_given() {
    for code in ["item_changed", "item_closed"] {
        let orca = bot_chat().await;
        orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
        let (_service, mut client) = app(&orca).await;
        let asked = asked(&mut client).await;
        orca.refuse_with("bots.items.owner.comment", code);

        let reply = request(&mut client, reply_to(&asked, json!([{"selected": ["Merge now"]}]))).await;

        let outcome = reply["outcome"].as_str();
        assert!(!matches!(outcome, Some("adopted" | "unconfirmed")), "{code}: {reply}");
    }
}

#[tokio::test]
async fn an_older_orca_is_not_asked_about_items() {
    let orca = bot_chat().await;
    orca.forget("bots.items.v1");
    orca.put_item_question("item-1", "Rose", "chat-a", "e1", merge_or_wait());
    let (_service, mut client) = app(&orca).await;
    pane_until(&mut client, PANE, |agent| agent["chat_kind"] == "bot").await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert!(pending(&mut client).await.is_empty());
    assert_eq!(orca.requests_for("bots.items."), 0);
    pane_until(&mut client, PANE, |agent| agent["status"] == "idle").await;
}

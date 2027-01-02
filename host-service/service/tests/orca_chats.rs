use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::support;
use crate::support::fake_orca::{FakeOrca, SUGGESTIONS, recorded_chat};
use crate::support::{FakeHerdr, HANG_LIMIT, TestClient, TestHostService, recorded, start_service_paired_with_orca, unique_socket};

static NEXT_STREAM: AtomicUsize = AtomicUsize::new(0);
const CHAT: &str = "orca:chat-a";

async fn paired(orca: &FakeOrca) -> TestHostService {
    start_service_paired_with_orca(unique_socket(), orca, None, None).await
}

async fn orca_with_a_chat() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", "session-a");
    orca
}

async fn app(service: &TestHostService) -> TestClient {
    let mut client = TestClient::connect(service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
        "accepts_agent_sources": true, "accepts_herdr_state": true});
    assert_eq!(client.request(hello).await["type"], "welcome");
    client
}

async fn list(client: &mut TestClient) -> Value {
    client.request(json!({"type": "agents.list", "request_id": "list"})).await
}

async fn list_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let reply = list(client).await;
        if condition(&reply) {
            return reply;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("清單沒有變成預期的樣子:{}", list(client).await);
}

fn agent<'a>(list: &'a Value, pane_id: &str) -> &'a Value {
    let mut agents = list["agents"].as_array().into_iter().flatten();
    agents.find(|agent| agent["pane_id"] == pane_id).unwrap_or(&Value::Null)
}

async fn reference(client: &mut TestClient) -> String {
    let list = list_until(client, |list| agent(list, CHAT)["conversation"].is_string()).await;
    agent(&list, CHAT)["conversation"].as_str().unwrap().to_owned()
}

async fn open(client: &mut TestClient, limit: usize, cursor: Option<&Value>) -> Value {
    let conversation = reference(client).await;
    let stream = format!("stream-{}", NEXT_STREAM.fetch_add(1, Ordering::Relaxed));
    let mut request = json!({"type": "conversation.open", "request_id": "open", "stream_id": stream, "conversation": conversation, "limit": limit});
    if let Some(cursor) = cursor {
        request["cursor"] = cursor.clone();
    }
    let opened = client.request(request).await;
    assert_eq!(opened["type"], "conversation.open.result", "{opened}");
    opened["page"].clone()
}

async fn older(client: &mut TestClient, cursor: &Value, limit: usize) -> Value {
    let conversation = reference(client).await;
    let request = json!({"type": "conversation.older", "request_id": "older", "conversation": conversation, "cursor": cursor, "limit": limit});
    let page = client.request(request).await;
    assert_eq!(page["type"], "conversation.older.result", "{page}");
    page["page"].clone()
}

async fn update(client: &mut TestClient) -> Value {
    let update = client.receive().await;
    assert_eq!(update["type"], "conversation.update", "{update}");
    update["page"].clone()
}

fn messages(page: &Value) -> Vec<Value> {
    let messages = page["messages"].as_array().unwrap_or_else(|| panic!("{page}"));
    messages.iter().map(|text| serde_json::from_str(text.as_str().unwrap()).unwrap()).collect()
}

fn texts(page: &Value) -> Vec<String> {
    let text = |message: &Value| message["parts"][0]["text"].as_str().unwrap().to_owned();
    messages(page).iter().map(text).collect()
}

fn outline(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            let part = &message["parts"][0];
            let content = ["name", "text", "count", "kind"].iter().find_map(|field| match &part[*field] {
                Value::Null => None,
                Value::String(text) => Some(text.clone()),
                other => Some(other.to_string()),
            });
            format!(
                "{} {}: {}",
                message["role"].as_str().unwrap(),
                part["type"].as_str().unwrap(),
                content.unwrap_or_default()
            )
        })
        .collect()
}

#[tokio::test]
async fn a_host_with_only_orca_serves_an_app_that_accepts_agent_sources() {
    let orca = orca_with_a_chat().await;
    let service = paired(&orca).await;
    let mut client = app(&service).await;

    let conversation = reference(&mut client).await;
    let list = list(&mut client).await;

    assert_eq!(
        list["agents"],
        json!([{"pane_id": CHAT, "workspace_id": "", "tab_id": "", "agent": "claude", "status": "idle", "title": "對話 chat-a",
            "title_is_default": false, "session_title": "對話 chat-a", "cwd": "/Users/demo/Projects/seed-list",
            "session": {"source": "orca", "agent": "claude", "kind": "id", "value": "session-a"},
            "source": "orca", "source_name": "Orca", "capabilities": ["read", "send", "stop", "answer", "attach"], "conversation": conversation}])
    );
    assert_eq!(list["agent_sources"], json!([{"id": "orca", "name": "Orca", "state": "available"}]));
    assert_eq!(list["herdr_state"], "not_installed");
}

#[tokio::test]
async fn a_host_that_never_paired_does_not_mention_orca() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
    ])
    .await;
    let service = support::start_service_with_orca(herdr.socket.clone(), Default::default()).await;
    let mut client = app(&service).await;

    let list = list(&mut client).await;

    assert_eq!(list["type"], "agents.list.result");
    assert_eq!(list.get("agent_sources"), None);
}

#[tokio::test]
async fn orca_going_down_makes_only_its_chats_unusable() {
    let herdr = FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await;
    let mut orca = orca_with_a_chat().await;
    let service = start_service_paired_with_orca(herdr.socket.clone(), &orca, None, None).await;
    let mut client = app(&service).await;
    let herdr_agents = |list: &Value| {
        let mut agents = list["agents"].as_array().unwrap().clone();
        agents.retain(|agent| agent.get("source").is_none());
        agents
    };
    reference(&mut client).await;
    let healthy = list(&mut client).await;
    assert_eq!(herdr_agents(&healthy).len(), 3);

    orca.stop().await;
    let down = list_until(&mut client, |list| list["agent_sources"][0]["state"] == "not_running").await;

    assert_eq!(agent(&down, CHAT)["status"], "unknown");
    assert_eq!(agent(&down, CHAT)["capabilities"], json!([]));
    assert_eq!(agent(&down, CHAT).get("conversation"), None);
    assert_eq!(herdr_agents(&down), herdr_agents(&healthy));

    orca.listen().await;
    reference(&mut client).await;
}

#[tokio::test]
async fn an_orca_without_the_chat_methods_is_an_unsupported_version() {
    let orca = orca_with_a_chat().await;
    orca.refuse(Some("agentSession.subscribeStatus"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;

    let list = list_until(&mut client, |list| list["agent_sources"].is_array()).await;

    assert_eq!(list["agent_sources"][0]["state"], "unsupported_version");
}

#[tokio::test]
async fn a_status_is_reported_only_when_orca_says_so_clearly() {
    let orca = orca_with_a_chat().await;
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let child = |kind: &str, state: &str| json!([{"id": "child", "kind": kind, "state": state}]);

    for (summary, expected) in [
        (json!({"status": "working"}), "working"),
        (json!({"status": "attention"}), "blocked"),
        (json!({"status": "idle", "turnOutcome": "success"}), "done"),
        (json!({"status": "working", "awaitsAnswer": true}), "blocked"),
        (json!({"status": "idle", "turnOutcome": "failure"}), "done"),
        (json!({"status": "idle"}), "idle"),
        (json!({"status": null}), "unknown"),
        (json!({"status": "idle", "turnOutcome": "cancellation"}), "idle"),
        (json!({"status": "paused"}), "unknown"),
        (json!({"status": "idle", "turnOutcome": "interruption"}), "idle"),
        (json!({"status": "idle", "turnOutcome": "unconfirmed"}), "unknown"),
        (json!({"status": "idle", "turnOutcome": "superseded"}), "idle"),
        (json!({"status": "idle", "turnOutcome": "exploded"}), "unknown"),
        (
            json!({"status": "idle", "turnOutcome": "success", "children": child("agent", "working")}),
            "working",
        ),
        (
            json!({"status": "idle", "turnOutcome": "success", "children": child("agent", "waiting")}),
            "blocked",
        ),
        (
            json!({"status": "idle", "turnOutcome": "success", "children": child("agent", "unverifiable")}),
            "unknown",
        ),
        (
            json!({"status": "idle", "turnOutcome": "success", "children": child("command", "working")}),
            "done",
        ),
        (json!({"status": "working", "children": child("agent", "done")}), "working"),
        (json!({"status": "idle", "turnOutcome": "success", "children": child("agent", "done")}), "done"),
    ] {
        orca.change_summary("session-a", json!({"turnOutcome": null, "awaitsAnswer": null, "children": null}));
        orca.change_summary("session-a", summary.clone());
        let list = list_until(&mut client, |list| agent(list, CHAT)["status"] == expected).await;
        assert_eq!(agent(&list, CHAT)["status"], expected, "{summary}");
    }

    orca.forget_summary("session-a");
    list_until(&mut client, |list| agent(list, CHAT)["status"] == "unknown").await;
}

#[tokio::test]
async fn naming_a_chat_changes_no_status() {
    let orca = orca_with_a_chat().await;
    orca.change_summary("session-a", json!({"status": "idle", "turnOutcome": "success"}));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    list_until(&mut client, |list| agent(list, CHAT)["status"] == "done").await;

    orca.name_a_chat();
    orca.open_chat("chat-b", "session-b");

    let list = list_until(&mut client, |list| agent(list, "orca:chat-b")["status"] == "idle").await;
    assert_eq!(agent(&list, CHAT)["status"], "done");
}

#[tokio::test]
async fn only_orcas_own_stop_note_reads_as_an_interruption() {
    let orca = orca_with_a_chat().await;
    for (id, text) in [
        ("orca:stop%3A1", "Cancellation requested."),
        ("orca:stop%3A2", "The agent did not stop."),
        ("orca:status-3", "Cancellation requested."),
    ] {
        orca.write_item("session-a", json!({"itemId": id, "revision": 1, "body": {"kind": "status", "text": text}}));
    }
    let service = paired(&orca).await;
    let mut client = app(&service).await;

    let page = open(&mut client, 10, None).await;

    assert_eq!(
        outline(&messages(&page)),
        [
            "system interruption: stopped",
            "system note: The agent did not stop.",
            "system note: Cancellation requested."
        ]
    );
}

#[tokio::test]
async fn a_question_codex_does_not_wait_for_reads_like_a_question() {
    let orca = orca_with_a_chat().await;
    orca.ask_without_stopping("session-a", json!([{"title": "選哪個顏色?", "options": ["紅色", "藍色"]}, {"title": "名稱?"}]));
    let service = paired(&orca).await;
    let mut client = app(&service).await;

    let page = open(&mut client, 10, None).await;

    let asked = &messages(&page)[0]["parts"][0];
    assert_eq!(
        (&asked["type"], &asked["name"], &asked["id"]),
        (&json!("toolCall"), &json!("AskUserQuestion"), &json!("call-question"))
    );
    let input = asked["input"].as_str().and_then(|input| input.strip_prefix("questions: "));
    let questions: Value = serde_json::from_str(input.unwrap()).unwrap();
    assert_eq!(
        questions,
        json!([{"question": "選哪個顏色?", "header": "", "multiSelect": false, "options": [{"label": "紅色"}, {"label": "藍色"}]},
            {"question": "名稱?", "header": "", "multiSelect": false, "options": []}])
    );
}

#[tokio::test]
async fn a_chat_is_paged_backwards_and_resumed_from_its_cursor_without_gaps_or_repeats() {
    let mut orca = orca_with_a_chat().await;
    for number in 1..=45 {
        orca.say("session-a", if number % 2 == 1 { "user" } else { "assistant" }, &format!("第 {number} 句"));
    }
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let numbered = |range: std::ops::RangeInclusive<u32>| range.map(|number| format!("第 {number} 句")).collect::<Vec<_>>();

    let opened = open(&mut client, 10, None).await;
    assert_eq!(opened["reset"], true);
    assert_eq!(texts(&opened), numbered(36..=45));
    let mut read = texts(&opened);
    let mut cursor = opened["older_cursor"].clone();
    while !cursor.is_null() {
        let page = older(&mut client, &cursor, 10).await;
        read.splice(0..0, texts(&page));
        cursor = page.get("older_cursor").cloned().unwrap_or_default();
    }
    assert_eq!(read, numbered(1..=45));

    orca.say("session-a", "user", "第 46 句");
    let live = update(&mut client).await;
    assert_eq!(texts(&live), ["第 46 句"]);

    orca.stop().await;
    assert_eq!(client.receive().await["ended"], "unreadable");
    for number in 47..=300 {
        orca.say("session-a", "assistant", &format!("第 {number} 句"));
    }
    orca.listen().await;
    let resumed = open(&mut client, 10, Some(&live["cursor"])).await;
    assert_eq!(resumed["reset"], false);
    assert_eq!(texts(&resumed), numbered(47..=300));

    orca.say("session-a", "user", "第 301 句");
    assert_eq!(texts(&update(&mut client).await), ["第 301 句"]);
}

#[tokio::test]
async fn a_changed_message_is_sent_again_under_the_same_id_but_not_when_it_is_out_of_reach() {
    let orca = orca_with_a_chat().await;
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let said = |id: &str, sequence: Option<u64>, text: &str| {
        json!({"itemId": id, "revision": 1, "sequence": sequence, "sequenceIndex": 0, "observedAt": 1_767_225_600_000_u64, "shortened": null,
            "body": {"kind": "message", "role": "assistant", "blocks": [{"type": "text", "text": text}]}})
    };
    for number in 1..=5 {
        orca.write_item("session-a", said(&format!("item-{number}"), None, &format!("第 {number} 句")));
    }
    let opened = open(&mut client, 2, None).await;
    assert_eq!(texts(&opened), ["第 4 句", "第 5 句"]);

    orca.write_item("session-a", said("item-1", Some(1), "第 1 句改了"));
    orca.write_item("session-a", said("item-5", Some(5), "第 5 句"));
    orca.write_item("session-a", said("item-5", Some(5), "第 5 句改了"));

    let changed = update(&mut client).await;
    assert_eq!(texts(&changed), ["第 5 句改了"]);
    assert_eq!(messages(&changed)[0]["id"], "item-5");
}

#[tokio::test]
async fn the_app_starts_over_when_orca_drops_a_message_or_its_journal() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "user", "一");
    orca.say("session-a", "assistant", "二");
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let opened = open(&mut client, 10, None).await;

    orca.remove_item("session-a", "orca:session-a-2");
    let after_removal = update(&mut client).await;
    assert_eq!(after_removal["reset"], true);
    assert_eq!(texts(&after_removal), ["一"]);

    orca.renew_journal("session-a");
    let mut client = app(&service).await;
    let resumed = open(&mut client, 10, Some(&opened["cursor"])).await;
    assert_eq!(resumed["reset"], true);
    assert_eq!(texts(&resumed), ["一"]);
}

#[tokio::test]
async fn clearing_a_chat_ends_the_open_conversation_and_offers_the_new_one() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "user", "清掉前");
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let before = reference(&mut client).await;
    open(&mut client, 10, None).await;

    orca.open_chat("chat-a", "session-b");
    orca.say("session-b", "user", "清掉後");
    assert_eq!(client.receive().await["ended"], "replaced");

    list_until(&mut client, |list| {
        agent(list, CHAT)["conversation"].is_string() && agent(list, CHAT)["conversation"] != before.as_str()
    })
    .await;
    assert_eq!(texts(&open(&mut client, 10, None).await), ["清掉後"]);
}

async fn replayed(agent: &str) -> (Vec<Value>, Vec<Value>) {
    let orca = orca_with_a_chat().await;
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    open(&mut client, 1000, None).await;
    let events = recorded_chat(agent);
    for event in &events {
        orca.replay("session-a", event);
    }
    orca.say("session-a", "user", "錄音結束");
    let mut live: Vec<Value> = Vec::new();
    loop {
        let page = update(&mut client).await;
        assert_eq!(page["reset"], false);
        for message in messages(&page) {
            match live.iter_mut().find(|known| known["id"] == message["id"]) {
                Some(known) => *known = message,
                None => live.push(message),
            }
        }
        if live.last().unwrap()["parts"][0]["text"] == "錄音結束" {
            break;
        }
    }
    let reopened = messages(&open(&mut client, 1000, None).await);
    (live, reopened)
}

#[tokio::test]
async fn a_recorded_claude_chat_reads_like_any_other_conversation() {
    let (mut live, mut reopened) = replayed("claude").await;

    assert_eq!(
        outline(&reopened),
        [
            "user text: 請建立 seeds.txt,做完回覆「完成」。",
            "user text: 這一行不用理會",
            "assistant thinking: 我會在工作資料夾執行 `touch seeds.txt`。",
            "assistant toolCall: Bash",
            "user toolResult: (Bash completed with no output)",
            "assistant text: 完成",
            "user text: 請建立 weeds.txt,被拒絕就回覆「已拒絕」。",
            "assistant toolCall: Bash",
            "user toolResult: User denied this action.",
            "assistant text: 已拒絕",
            "user text: 請問我要選哪個顏色,再回覆我選的顏色。",
            "assistant toolCall: AskUserQuestion",
            "user toolResult: 藍色",
            "assistant text: 藍色",
            "user text: 寫一篇關於海的故事。",
            "assistant thinking: 先想好故事的走向,不用工具。\n\n",
            "assistant text: **退潮的守燈人**\n\n每天早上海鷗還沒醒,阿海就走下碼頭的石階,數一數潮池。\n\n一共有十一個,每一個都有名字。\n\n那天早上,第十二個潮池出現了。",
            "system interruption: stopped",
            "user text: 請回覆「回來了」。",
            "assistant text: 回來了",
            "user text: 錄音結束",
        ]
    );
    let result = |text: &str| {
        reopened
            .iter()
            .map(|message| &message["parts"][0])
            .find(|part| part["text"] == text && part["type"] == "toolResult")
            .unwrap()
    };
    assert_eq!(result("(Bash completed with no output)")["isError"], false);
    assert_eq!(result("User denied this action.")["isError"], true);
    let answer = result("藍色");
    assert_eq!(answer["outcome"], "answered");
    assert_eq!(answer["answers"], json!([{"question": "選哪個顏色?", "selected": ["藍色"]}]));
    live.sort_by_key(|message| message["id"].to_string());
    reopened.sort_by_key(|message| message["id"].to_string());
    assert_eq!(live, reopened, "逐則收到的與重新讀取的一樣");
}

#[tokio::test]
async fn a_recorded_codex_chat_reads_like_any_other_conversation() {
    let (mut live, mut reopened) = replayed("codex").await;

    assert_eq!(
        outline(&reopened),
        [
            "user text: 請回覆「收到」。",
            "assistant text: 收到",
            "user text: 請建立 ../weeds.txt,再告訴我結果。",
            "assistant toolCall: shell",
            "user toolResult: ",
            "user text: 請建立 ../seeds.txt,做完告訴我。",
            "assistant toolCall: shell",
            "user toolResult: ",
            "assistant text: 完成",
            "user text: 寫一篇關於海的故事。",
            "assistant text: 會記得名字的海\n\n那年",
            "system interruption: stopped",
            "user text: 先問我要選哪個顏色,我回答後再回覆。",
            "assistant toolCall: AskUserQuestion",
            "user toolResult: 藍色",
            "assistant text: 選了藍色",
            "user text: 錄音結束",
        ]
    );
    live.sort_by_key(|message| message["id"].to_string());
    reopened.sort_by_key(|message| message["id"].to_string());
    assert_eq!(live, reopened, "逐則收到的與重新讀取的一樣");
}

#[tokio::test]
async fn secrets_in_a_chat_are_masked_like_in_any_other_conversation() {
    let orca = orca_with_a_chat().await;
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    orca.say("session-a", "assistant", &format!("權杖是 {secret}"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;

    let page = open(&mut client, 10, None).await;

    assert!(!page.to_string().contains(&secret), "{page}");
}

fn report(used: i64, window: i64) -> Value {
    json!({"used": {"kind": "report", "usedTokens": used, "windowTokens": window}})
}

async fn context_of_an_opened_chat(usage: Value) -> Value {
    let orca = orca_with_a_chat().await;
    orca.answers("agentSession.options", json!({"contextUsage": {"current": usage}}));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    open(&mut client, 20, None).await["progress"]["context"].clone()
}

#[tokio::test]
async fn a_chat_shows_the_context_usage_orca_reports() {
    let orca = orca_with_a_chat().await;
    orca.answers("agentSession.options", json!({"contextUsage": {"current": report(1_200, 200_000)}}));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let page = open(&mut client, 20, None).await;
    assert_eq!(page["progress"]["context"], json!({"tokens": 1_200, "limit": 200_000}));

    orca.push_context("session-a", report(3_000, 200_000));
    let page = update(&mut client).await;
    assert_eq!(page["progress"]["context"], json!({"tokens": 3_000, "limit": 200_000}));
}

#[tokio::test]
async fn an_estimated_context_adds_every_token_kind_to_its_window() {
    let estimate = json!({"window": {"tokens": 1_000_000, "capturedAt": 1}, "used": {"kind": "estimate", "capturedAt": 2,
        "usage": {"inputTokens": 10, "cacheCreationInputTokens": 20, "cacheReadInputTokens": 30, "outputTokens": 40}}});
    assert_eq!(context_of_an_opened_chat(estimate).await, json!({"tokens": 100, "limit": 1_000_000}));
}

#[tokio::test]
async fn a_context_orca_does_not_know_is_not_guessed() {
    for usage in [
        json!({"used": {"kind": "unknown"}, "window": {"tokens": 200_000, "capturedAt": 1}}),
        json!({"used": {"kind": "percentage"}}),
        json!({"window": {"tokens": 200_000, "capturedAt": 1}}),
    ] {
        assert_eq!(context_of_an_opened_chat(usage.clone()).await, Value::Null, "{usage}");
    }
}

/// 對話開著時,Orca 回報 Agent 自己的 session id:可續接清單不列它,續接不會兩邊同時寫。
#[tokio::test]
async fn the_session_of_an_open_chat_is_not_offered_for_resuming() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", "session-a");
    orca.change_summary(
        "session-a",
        json!({"providerSession": {"key": "session_id", "id": "0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f"}}),
    );
    let home = tempfile::tempdir().unwrap();
    let project = "/Users/demo/Projects/seed-list";
    let folder = home
        .path()
        .join(".claude/projects")
        .join(purrdr_host_service::transcript::claude_project_folder(project));
    std::fs::create_dir_all(&folder).unwrap();
    let line = json!({"type": "user", "cwd": project, "message": {"role": "user", "content": "繼續"}});
    std::fs::write(folder.join("0b9e6f1c-2d4a-4c8e-9f00-5a1b2c3d4e5f.jsonl"), format!("{line}\n")).unwrap();
    let service = start_service_paired_with_orca(unique_socket(), &orca, Some(home.path().to_owned()), None).await;
    let mut client = TestClient::connect(&service).await;
    client
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
                        "accepts_agent_sources": true, "accepts_herdr_state": true}))
        .await;
    tokio::time::timeout(HANG_LIMIT, async {
        while client.request(json!({"type": "agents.list", "request_id": "list"})).await["agents"]
            .as_array()
            .unwrap()
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let reply = client.request(json!({"type": "sessions.list", "request_id": "sessions"})).await;

    assert_eq!(reply["sessions"], json!([]), "{reply}");
    assert!(reply.get("running_unknown").is_none(), "{reply}");
}

/// 一封信:(寄件者位址, 名字, 主旨, 內文)。
type Mail<'a> = (&'a str, &'a str, &'a str, &'a str);

/// Orca 1.4.324 寫給收件 Agent 的信封,欄位範圍以 UTF-16 計;一次多封時信封之間空一行。
fn mail_item(mails: &[Mail]) -> Value {
    let length = |text: &str| text.encode_utf16().count();
    let payload = r#"{"taskId":"task_1"}"#;
    let (mut text, mut senders, mut sent) = (String::new(), Vec::new(), Vec::new());
    for (number, (address, name, subject, body)) in mails.iter().enumerate() {
        if number > 0 {
            text.push_str("\n\n");
        }
        text.push_str(&format!("──── From: {} ({address}) (handoff) ────\nSubject: ", address.to_uppercase()));
        let field = |text: &mut String, value: &str| {
            let start = length(text);
            text.push_str(value);
            json!([start, start + length(value)])
        };
        let subject = field(&mut text, subject);
        text.push('\n');
        let body = field(&mut text, body);
        text.push_str("\n[Payload: ");
        let payload = field(&mut text, payload);
        text.push_str(&format!(
            "]\n[Reply: orca orchestration reply --id msg_{number} --body '...']\n{}",
            "─".repeat(60)
        ));
        senders.push(json!({"name": name, "agent": "claude", "relation": "worker",
            "party": {"address": address, "terminalHandle": null, "orcaSessionId": null}}));
        sent.push(json!({"messageId": format!("msg_{number}"), "runId": "run_1", "from": address,
            "content": {"subject": subject, "body": body, "payload": payload}}));
    }
    agent_item(
        &text,
        json!({"kind": "agent", "senders": senders,
        "orchestration": {"message": "mail-notice", "mailbox": "run:run_1", "dispatchId": null, "messages": sent}}),
    )
}

fn agent_item(text: &str, from: Value) -> Value {
    json!({"itemId": "orca:mail-1", "revision": 1,
        "body": {"kind": "message", "role": "user", "blocks": [{"type": "text", "text": text}], "from": from}})
}

fn mail_from_a_worker() -> Value {
    mail_item(&[("structworker_5c85", "審查工人", "#559 完成 🎉", "已併入,CI 通過 ✅。\n詳見 PR。")])
}

/// 看得懂 `agentMessages` 與 `quiet` 的 app。
async fn app_reading_agent_messages(service: &TestHostService) -> TestClient {
    let mut client = TestClient::connect(service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
        "accepts_agent_sources": true, "accepts_herdr_state": true, "accepts_agent_messages": true});
    let welcome = client.request(hello).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("agent_messages")), "{welcome}");
    client
}

/// 寫進一則項目後,app 看到的訊息。
async fn shown_item(item: Value, reads_agent_messages: bool) -> Vec<Value> {
    let orca = orca_with_a_chat().await;
    orca.write_item("session-a", item);
    let service = paired(&orca).await;
    let mut client = if reads_agent_messages {
        app_reading_agent_messages(&service).await
    } else {
        app(&service).await
    };
    let page = open(&mut client, 10, None).await;
    messages(&page)
}

fn role_and_parts(messages: &[Value]) -> Vec<Value> {
    messages.iter().map(|message| json!([message["role"], message["parts"]])).collect()
}

#[tokio::test]
async fn mail_from_another_agent_does_not_read_as_the_persons_words() {
    let shown = shown_item(mail_from_a_worker(), false).await;

    assert_eq!(
        role_and_parts(&shown),
        [json!(["system", [{"type": "note", "text": "審查工人\n#559 完成 🎉\n已併入,CI 通過 ✅。\n詳見 PR。"}]])]
    );
}

#[tokio::test]
async fn an_app_that_reads_agent_messages_gets_the_mail_as_fields() {
    let shown = shown_item(mail_from_a_worker(), true).await;

    assert_eq!(
        role_and_parts(&shown),
        [json!(["system", [{"type": "agentMessages", "direction": "received",
            "items": [{"name": "審查工人", "subject": "#559 完成 🎉", "body": "已併入,CI 通過 ✅。\n詳見 PR。"}]}]])]
    );
}

#[tokio::test]
async fn a_chat_first_read_from_another_host_version_is_read_again_from_the_start() {
    let orca = orca_with_a_chat().await;
    orca.write_item("session-a", mail_from_a_worker());
    orca.say("session-a", "assistant", "收到");
    let service = paired(&orca).await;
    for cursor in ["2.0.epoch-session-a", "0.31.0-beta.121~2.0.epoch-session-a"] {
        let mut client = app_reading_agent_messages(&service).await;

        let opened = open(&mut client, 10, Some(&json!(cursor))).await;
        let earlier = older(&mut client, &json!(cursor), 10).await;

        for page in [opened, earlier] {
            assert_eq!(page["reset"], true, "{cursor}: {page}");
            let kinds: Vec<Value> = messages(&page).iter().map(|message| message["parts"][0]["type"].clone()).collect();
            assert_eq!(kinds, ["agentMessages", "text"], "{cursor}");
        }
    }
}

#[tokio::test]
async fn one_message_with_several_mails_lists_them_in_order() {
    let item = mail_item(&[("worker_1", "甲 🚀", "第一封", "內文一"), ("worker_2", "乙", "第二封 🎯", "內文二 中文")]);

    let shown = shown_item(item, true).await;

    assert_eq!(
        shown[0]["parts"][0]["items"],
        json!([{"name": "甲 🚀", "subject": "第一封", "body": "內文一"}, {"name": "乙", "subject": "第二封 🎯", "body": "內文二 中文"}]),
        "{shown:#?}"
    );
}

#[tokio::test]
async fn a_secret_in_agent_mail_is_hidden() {
    let token = format!("ghp_{}", "a".repeat(36));
    let item = mail_item(&[("worker_1", "甲", "金鑰", &format!("用 {token}"))]);

    let shown = shown_item(item, true).await;

    assert_eq!(shown[0]["parts"][0]["items"][0]["body"], "用 [REDACTED]", "{shown:#?}");
}

#[tokio::test]
async fn a_person_typing_something_that_looks_like_an_envelope_is_still_the_person() {
    let text = mail_from_a_worker()["body"]["blocks"][0]["text"].as_str().unwrap().to_owned();
    let item = json!({"itemId": "orca:typed-1", "revision": 1,
        "body": {"kind": "message", "role": "user", "blocks": [{"type": "text", "text": text}]}});

    let shown = shown_item(item, true).await;

    assert_eq!(role_and_parts(&shown), [json!(["user", [{"type": "text", "text": text}]])]);
}

#[tokio::test]
async fn the_shared_agent_message_cases() {
    let document: Value = serde_json::from_str(include_str!("../../../protocol/agent-message-cases.json")).unwrap();

    let mut wrong = Vec::new();
    for case in document["cases"].as_array().unwrap() {
        for (field, reads_agent_messages) in [("messages", true), ("without_agent_messages", false)] {
            let shown = Value::Array(role_and_parts(&shown_item(case["item"].clone(), reads_agent_messages).await));
            if shown != case[field] {
                wrong.push(format!("{} {field}: {shown}", case["name"]));
            }
        }
    }

    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn background_task(fields: Value) -> Value {
    let mut block = json!({"type": "background-task", "taskId": "b1", "kind": "command", "label": "cargo test", "state": "working",
        "parentToolUseId": "toolu_1", "startedAt": 1_767_225_600_000_u64});
    block.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    block
}

/// 系統訊息裡有這些區塊時,app 看到的片段。
async fn shown_blocks(blocks: Value) -> Value {
    let item = json!({"itemId": "orca:task-1", "revision": 1, "body": {"kind": "message", "role": "system", "blocks": blocks}});
    shown_item(item, true).await[0]["parts"].clone()
}

#[tokio::test]
async fn background_work_already_told_in_words_is_not_told_again() {
    for (told, fields) in [
        ("Started background command \"cargo test\"", json!({})),
        ("Started background agent \"審查\"", json!({"kind": "agent", "label": "審查"})),
        (
            "Started background workflow \"發行\"",
            json!({"kind": "workflow", "label": "發行", "state": "waiting"}),
        ),
        ("Started background monitor", json!({"kind": "monitor", "label": " ", "state": "monitoring"})),
        ("Background command \"cargo test\" finished", json!({"state": "done"})),
        ("Background command \"cargo test\" failed", json!({"state": "blocked"})),
        ("Background command \"cargo test\" was stopped", json!({"state": "idle"})),
        ("Background command \"cargo test\" stopped reporting", json!({"state": "unverifiable"})),
        ("Background task \"cargo test\" stopped reporting", json!({"kind": "later", "state": "later"})),
        ("測試全過", json!({"state": "done", "summary": " 測試全過 ", "error": "沒用到"})),
        ("磁碟滿了", json!({"state": "blocked", "summary": "", "error": "磁碟滿了"})),
    ] {
        let shown = shown_blocks(json!([{"type": "text", "text": told}, background_task(fields)])).await;

        assert_eq!(shown, json!([{"type": "note", "text": told}]));
    }
}

#[tokio::test]
async fn background_work_nobody_told_in_words_is_told_once_each() {
    let started = json!({"type": "note", "text": "Started background command \"cargo test\""});

    let alone = shown_blocks(json!([background_task(json!({}))])).await;
    let beside_other_words = shown_blocks(json!([{"type": "text", "text": "先跑測試"}, background_task(json!({}))])).await;
    let twice_told_once = shown_blocks(json!([{"type": "text", "text": started["text"]}, background_task(json!({})), background_task(json!({}))])).await;

    assert_eq!(alone, json!([started]));
    assert_eq!(beside_other_words, json!([{"type": "note", "text": "先跑測試"}, started]));
    assert_eq!(twice_told_once, json!([started, started]));
}

#[tokio::test]
async fn what_the_host_does_not_know_is_still_said_to_be_unknown() {
    let later = json!({"type": "background-plan", "label": "cargo test"});
    let incomplete = json!({"type": "background-task", "taskId": "b1"});

    let shown = shown_blocks(json!([{"type": "text", "text": "先跑測試"}, later, incomplete])).await;

    let kinds: Vec<&Value> = shown.as_array().unwrap().iter().map(|part| &part["type"]).collect();
    assert_eq!(kinds, ["note", "unrecognized", "unrecognized"]);
}

#[tokio::test]
async fn a_reply_that_only_says_stay_silent_is_not_shown() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "assistant", "NO_REPLY");
    orca.say("session-a", "assistant", "NO_REPLY.md 已更新");
    let service = paired(&orca).await;
    let mut client = app(&service).await;

    let page = open(&mut client, 10, None).await;

    assert_eq!(texts(&page), ["NO_REPLY.md 已更新"]);
}

fn reply_item(revision: u64, text: &str) -> Value {
    json!({"itemId": "orca:reply-1", "revision": revision,
        "body": {"kind": "message", "role": "assistant", "blocks": [{"type": "text", "text": text}]}})
}

#[tokio::test]
async fn a_half_written_marker_is_taken_back_from_an_app_that_does_not_read_quiet() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "user", "有事嗎");
    orca.write_item("session-a", reply_item(1, "NO_"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    assert_eq!(texts(&open(&mut client, 10, None).await), ["有事嗎", "NO_"]);

    orca.write_item("session-a", reply_item(2, "NO_REPLY"));
    let page = update(&mut client).await;

    assert_eq!((page["reset"].as_bool(), texts(&page)), (Some(true), vec!["有事嗎".to_owned()]), "{page}");
}

#[tokio::test]
async fn a_marker_finished_after_resuming_is_taken_back_too() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "user", "有事嗎");
    let reply = |revision, text| {
        let mut item = reply_item(revision, text);
        item["sequence"] = json!(2);
        item
    };
    orca.write_item("session-a", reply(1, "NO_"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let cursor = open(&mut client, 10, None).await["cursor"].clone();
    let mut again = app(&service).await;
    let page = open(&mut again, 10, Some(&cursor)).await;
    assert_eq!((page["reset"].as_bool(), texts(&page)), (Some(false), Vec::new()));

    orca.write_item("session-a", reply(2, "NO_REPLY"));
    let page = update(&mut again).await;

    assert_eq!((page["reset"].as_bool(), texts(&page)), (Some(true), vec!["有事嗎".to_owned()]), "{page}");
}

#[tokio::test]
async fn two_apps_with_the_same_chat_open_each_get_what_they_read() {
    let orca = orca_with_a_chat().await;
    let service = paired(&orca).await;
    let mut reads = app_reading_agent_messages(&service).await;
    let mut does_not = app(&service).await;
    open(&mut reads, 10, None).await;
    open(&mut does_not, 10, None).await;

    orca.write_item("session-a", mail_from_a_worker());

    let kind = |page: Value| messages(&page)[0]["parts"][0]["type"].clone();
    assert_eq!(kind(update(&mut reads).await), "agentMessages");
    assert_eq!(kind(update(&mut does_not).await), "note");
}

#[tokio::test]
async fn resuming_after_a_half_written_marker_starts_over() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "user", "有事嗎");
    orca.write_item("session-a", reply_item(1, "NO_"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let cursor = open(&mut client, 10, None).await["cursor"].clone();

    orca.write_item("session-a", reply_item(2, "NO_REPLY"));
    let mut again = app(&service).await;
    let page = open(&mut again, 10, Some(&cursor)).await;

    assert_eq!((page["reset"].as_bool(), texts(&page)), (Some(true), vec!["有事嗎".to_owned()]), "{page}");
}

/// 下一個帶建議的更新;沒有新訊息。
async fn suggested(client: &mut TestClient) -> Value {
    let page = update(client).await;
    assert_eq!((page["reset"].as_bool(), texts(&page)), (Some(false), Vec::new()), "{page}");
    page["suggestion"].clone()
}

#[tokio::test]
async fn a_suggestion_appears_changes_and_goes_away_without_any_message() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "assistant", "做好了");
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let page = open(&mut client, 10, None).await;
    assert_eq!(page["suggestion"], json!({}), "打開時先清掉 app 手上的");

    orca.suggest("session-a", Some("幫我跑測試"));
    assert_eq!(suggested(&mut client).await, json!({"text": "幫我跑測試"}));
    let secret = format!("用 ghp_{} 登入", "a".repeat(36));
    orca.suggest("session-a", Some(&secret));
    assert_eq!(suggested(&mut client).await, json!({"text": "用 [REDACTED] 登入"}));
    orca.suggest("session-a", None);
    assert_eq!(suggested(&mut client).await, json!({}));

    orca.say("session-a", "user", "先不用");
    let page = update(&mut client).await;
    assert_eq!((texts(&page), page.get("suggestion")), (vec!["先不用".to_owned()], None), "沒有變就不帶");
}

#[tokio::test]
async fn opening_again_and_starting_over_leave_no_old_suggestion() {
    let orca = orca_with_a_chat().await;
    orca.say("session-a", "user", "一");
    orca.say("session-a", "assistant", "二");
    orca.suggest("session-a", Some("幫我跑測試"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    open(&mut client, 10, None).await;
    assert_eq!(suggested(&mut client).await, json!({"text": "幫我跑測試"}));

    orca.remove_item("session-a", "orca:session-a-2");
    let page = update(&mut client).await;
    assert_eq!((page["reset"].as_bool(), &page["suggestion"]), (Some(true), &json!({})), "{page}");
    assert_eq!(suggested(&mut client).await, json!({"text": "幫我跑測試"}), "還有效的再送一次");
    let cursor = page["cursor"].clone();

    orca.suggest("session-a", None);
    let mut again = app(&service).await;
    let page = open(&mut again, 10, Some(&cursor)).await;
    assert_eq!((page["reset"].as_bool(), &page["suggestion"]), (Some(false), &json!({})), "{page}");
    let older = older(&mut again, &page["cursor"], 10).await;
    assert_eq!(older.get("suggestion"), None, "較早的訊息不影響現在的建議");
}

#[tokio::test]
async fn a_suggestion_is_followed_after_orca_ends_the_subscription() {
    let orca = orca_with_a_chat().await;
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    open(&mut client, 10, None).await;
    orca.suggest("session-a", Some("幫我跑測試"));
    assert_eq!(suggested(&mut client).await, json!({"text": "幫我跑測試"}));

    orca.end_chat_subscriptions("session-a");
    orca.say("session-a", "assistant", "做好了");
    let page = update(&mut client).await;
    assert_eq!((texts(&page), page.get("suggestion")), (vec!["做好了".to_owned()], None), "沒有變就不帶");

    orca.end_chat_subscriptions("session-a");
    orca.suggest("session-a", None);
    assert_eq!(suggested(&mut client).await, json!({}));
}

#[tokio::test]
async fn an_orca_without_suggestions_is_not_asked_for_them() {
    let orca = orca_with_a_chat().await;
    orca.forget(SUGGESTIONS);
    orca.suggest("session-a", Some("幫我跑測試"));
    let service = paired(&orca).await;
    let mut client = app(&service).await;
    let page = open(&mut client, 10, None).await;
    assert_eq!(page.get("suggestion"), None);

    orca.say("session-a", "assistant", "做好了");
    let page = update(&mut client).await;
    assert_eq!((texts(&page), page.get("suggestion")), (vec!["做好了".to_owned()], None));
}

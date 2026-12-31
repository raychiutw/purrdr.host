use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::support::fake_orca::FakeOrca;
use crate::support::{HANG_LIMIT, TestClient, TestHostService, start_service_paired_with_orca, unique_socket};

static NEXT_STREAM: AtomicUsize = AtomicUsize::new(0);
const PANE_KEY: &str = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
const PANE: &str = "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da";
const ROOT: &str = "root-t";

async fn orca_with_a_named_terminal() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_terminal(PANE_KEY, ROOT);
    orca.name_conversation(PANE_KEY);
    orca
}

async fn app(orca: &FakeOrca) -> (TestHostService, TestClient) {
    app_at(orca, None).await
}

async fn app_at(orca: &FakeOrca, home: Option<PathBuf>) -> (TestHostService, TestClient) {
    let service = start_service_paired_with_orca(unique_socket(), orca, home, None).await;
    let mut client = TestClient::connect(&service).await;
    let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
        "accepts_agent_sources": true, "accepts_herdr_state": true});
    assert_eq!(client.request(hello).await["type"], "welcome");
    agent_until(&mut client, |agent| can(agent, "terminal")).await;
    (service, client)
}

async fn agent_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let mut agent = Value::Null;
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        let mut agents = list["agents"].as_array().into_iter().flatten();
        agent = agents.find(|agent| agent["pane_id"] == PANE).cloned().unwrap_or_default();
        if condition(&agent) {
            return agent;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("終端機 Agent 沒有變成預期的樣子:{agent}");
}

fn can(agent: &Value, capability: &str) -> bool {
    agent["capabilities"].as_array().is_some_and(|known| known.contains(&json!(capability)))
}

async fn reference(client: &mut TestClient) -> String {
    let agent = agent_until(client, |agent| can(agent, "read")).await;
    agent["conversation"].as_str().unwrap().to_owned()
}

async fn ask_to_open(client: &mut TestClient, conversation: &str, cursor: Option<&Value>) -> Value {
    let stream = format!("stream-{}", NEXT_STREAM.fetch_add(1, Ordering::Relaxed));
    let mut request = json!({"type": "conversation.open", "request_id": "open", "stream_id": stream, "conversation": conversation, "limit": 50});
    if let Some(cursor) = cursor {
        request["cursor"] = cursor.clone();
    }
    client.request(request).await
}

async fn open(client: &mut TestClient, cursor: Option<&Value>) -> Value {
    let conversation = reference(client).await;
    let opened = ask_to_open(client, &conversation, cursor).await;
    assert_eq!(opened["type"], "conversation.open.result", "{opened}");
    opened["page"].clone()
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

async fn wait_until(condition: impl Fn() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("一直沒有{what}");
}

#[tokio::test]
async fn a_terminal_conversation_shows_its_tools_thoughts_and_long_replies_in_full() {
    let orca = orca_with_a_named_terminal().await;
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let long = "長".repeat(5_000);
    let say = |id: &str, role: &str, blocks: Value| {
        orca.write_transcript(
            ROOT,
            json!({"id": id, "role": role, "blocks": blocks, "timestamp": 1_767_225_600_000_u64, "source": "transcript"}),
        );
    };
    say(
        "1",
        "user",
        json!([{"type": "text", "text": "看這張圖"}, {"type": "image-ref", "path": "/tmp/a.png"}]),
    );
    say("2", "reasoning", json!([{"type": "text", "text": "先想一下"}]));
    say(
        "3",
        "assistant",
        json!([{"type": "tool-call", "name": "Bash", "callId": "c1", "input": {"command": "touch seeds.txt"}}]),
    );
    say(
        "4",
        "tool",
        json!([{"type": "tool-result", "callId": "c1", "output": format!("權杖 {secret}"), "isError": true}]),
    );
    say(
        "5",
        "assistant",
        json!([{"type": "tool-call", "name": "shell", "callId": "c2", "input": "{\"command\":\"ls\"}"}]),
    );
    say(
        "6",
        "assistant",
        json!([{"type": "tool-call", "name": "apply_patch", "input": "*** Begin Patch"}]),
    );
    say(
        "7",
        "system",
        json!([{"type": "text", "text": "<task-notification>", "presentation": "provider-turn-start"}]),
    );
    say("8", "system", json!([{"type": "text", "text": "Conversation interrupted"}]));
    say("9", "assistant", json!([{"type": "text", "text": long}]));
    let (_service, mut client) = app(&orca).await;

    let page = open(&mut client, None).await;

    assert!(!page.to_string().contains(&secret), "{page}");
    let messages = messages(&page);
    let ids: Vec<&str> = messages.iter().map(|message| message["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["1", "2", "3", "4", "5", "6", "8", "9"]);
    assert_eq!(messages[0]["date"], "2026-01-01T00:00:00.000Z");
    let parts = |index: usize| &messages[index]["parts"];
    assert_eq!(*parts(0), json!([{"type": "text", "text": "看這張圖"}, {"type": "images", "count": 1}]));
    assert_eq!(*parts(1), json!([{"type": "thinking", "text": "先想一下"}]));
    let call = json!([{"type": "toolCall", "id": "c1", "name": "Bash", "displayName": "Bash", "input": "touch seeds.txt"}]);
    assert_eq!(*parts(2), call);
    assert_eq!(
        *parts(3),
        json!([{"type": "toolResult", "callId": "c1", "text": "權杖 [REDACTED]", "isError": true}])
    );
    assert_eq!(parts(4)[0]["input"], "ls");
    assert_eq!(parts(5)[0]["input"], "*** Begin Patch");
    assert_eq!(*parts(6), json!([{"type": "interruption", "kind": "stopped"}]));
    assert_eq!(*parts(7), json!([{"type": "text", "text": long}]));
    let roles: Vec<&str> = messages.iter().map(|message| message["role"].as_str().unwrap()).collect();
    assert_eq!(
        roles,
        ["user", "assistant", "assistant", "user", "assistant", "assistant", "system", "assistant"]
    );
}

#[tokio::test]
async fn clearing_a_terminal_ends_the_open_conversation_and_points_to_the_new_one() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "清掉前");
    let (_service, mut client) = app(&orca).await;
    let before = reference(&mut client).await;
    open(&mut client, None).await;

    orca.say_in_terminal("root-new", "user", "清掉後");
    orca.clear_terminal(PANE_KEY, "root-new");
    assert_eq!(client.receive().await["ended"], "replaced");

    agent_until(&mut client, |agent| {
        agent["conversation"].is_string() && agent["conversation"] != before.as_str()
    })
    .await;
    let refused = ask_to_open(&mut client, &before, None).await;
    assert_eq!(refused["code"], "transcript_not_allowed", "{refused}");
    assert_eq!(texts(&open(&mut client, None).await), ["清掉後"]);
}

#[tokio::test]
async fn a_read_right_after_clearing_never_shows_the_old_conversation() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "清掉前");
    let (_service, mut client) = app(&orca).await;
    let before = reference(&mut client).await;

    orca.clear_terminal(PANE_KEY, "root-new");
    let refused = ask_to_open(&mut client, &before, None).await;

    assert_eq!(refused["code"], "transcript_not_allowed", "{refused}");
    assert_eq!(orca.requests("nativeChat.readSession").len(), 0);
}

#[tokio::test]
async fn an_agent_that_cannot_be_matched_to_one_conversation_offers_only_its_terminal() {
    let copy = PANE_KEY.replace("cc", "dd");
    type Prepare = Box<dyn Fn(&FakeOrca)>;
    let status = |fields: Value| -> Prepare { Box::new(move |orca| orca.change_agent_status(PANE_KEY, fields.clone())) };
    let cases: [(&str, Prepare); 10] = [
        ("清單沒有識別碼", Box::new(|orca| orca.change_row(ROOT, json!({"orcaSessionId": ""})))),
        ("清單有兩列同一個識別碼", Box::new(move |orca| orca.open_terminal(&copy, ROOT))),
        ("分頁有兩列相符", Box::new(|orca| orca.duplicate_tab(PANE_KEY))),
        ("分頁還沒有識別碼", status(json!({"orcaSessionId": null}))),
        ("分頁是另一段對話", status(json!({"orcaSessionId": "root-x"}))),
        ("分頁是另一個 Pane", status(json!({"paneKey": "tab:leaf"}))),
        ("Agent 還沒回報自己的識別碼", status(json!({"providerSession": null}))),
        ("識別碼是空的", status(json!({"providerSession": {"key": "session_id", "id": ""}}))),
        ("兩邊說的 Agent 不同", status(json!({"agentType": "claude"}))),
        ("Orca 讀不了這種 Agent", {
            let change = status(json!({"agentType": "aider"}));
            Box::new(move |orca| {
                orca.change_row(ROOT, json!({"agent": "aider"}));
                change(orca);
            })
        }),
    ];

    for (what, prepare) in cases {
        let orca = orca_with_a_named_terminal().await;
        orca.say_in_terminal(ROOT, "user", "一");
        prepare(&orca);
        let (_service, mut client) = app(&orca).await;

        let agent = agent_until(&mut client, |_| true).await;

        assert!(can(&agent, "terminal") && !can(&agent, "read"), "{what}");
        assert_eq!(agent["conversation"], Value::Null, "{what}");
    }
}

#[tokio::test]
async fn an_open_conversation_ends_when_another_agent_claims_the_same_one() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "一");
    let (_service, mut client) = app(&orca).await;
    open(&mut client, None).await;

    orca.open_terminal(&PANE_KEY.replace("cc", "dd"), ROOT);

    assert_eq!(client.receive().await["ended"], "unreadable");
    agent_until(&mut client, |agent| can(agent, "terminal") && !can(agent, "read")).await;
}

#[tokio::test]
async fn an_orca_that_does_not_offer_transcripts_still_offers_the_terminal() {
    for method in ["nativeChat.unsubscribe", "session.tabs.listAll"] {
        let orca = orca_with_a_named_terminal().await;
        orca.say_in_terminal(ROOT, "user", "一");
        orca.refuse(Some(method));
        let (_service, mut client) = app(&orca).await;

        let agent = agent_until(&mut client, |_| true).await;

        assert!(can(&agent, "terminal") && !can(&agent, "read"), "{method}");
    }
}

#[tokio::test]
async fn a_refused_read_withdraws_reading_without_a_clipped_substitute() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "一");
    let (_service, mut client) = app(&orca).await;
    let conversation = reference(&mut client).await;
    orca.refuse(Some("nativeChat.readSession"));

    let refused = ask_to_open(&mut client, &conversation, None).await;

    assert_eq!(refused["type"], "error", "{refused}");
    agent_until(&mut client, |agent| can(agent, "terminal") && !can(agent, "read")).await;
    assert_eq!(orca.requests("agent.read").len(), 0);
}

#[tokio::test]
async fn a_conversation_opened_before_its_first_message_shows_it_when_it_is_written() {
    let orca = orca_with_a_named_terminal().await;
    let (_service, mut client) = app(&orca).await;
    let opened = open(&mut client, None).await;
    assert_eq!(texts(&opened), Vec::<String>::new());

    orca.say_in_terminal(ROOT, "user", "第一句");
    let first = update(&mut client).await;
    orca.say_in_terminal(ROOT, "assistant", "晚到的回覆");
    let second = update(&mut client).await;

    assert_eq!((texts(&first), texts(&second)), (vec!["第一句".to_owned()], vec!["晚到的回覆".to_owned()]));
    let resumed = open(&mut client, Some(&first["cursor"])).await;
    assert_eq!((resumed["reset"].as_bool(), texts(&resumed)), (Some(false), vec!["晚到的回覆".to_owned()]));
}

#[tokio::test]
async fn a_rewritten_transcript_starts_over() {
    let orca = orca_with_a_named_terminal().await;
    for text in ["一", "二", "三"] {
        orca.say_in_terminal(ROOT, "user", text);
    }
    let (_service, mut client) = app(&orca).await;
    let opened = open(&mut client, None).await;
    wait_until(|| orca.transcript_viewers() == 1, "開始追蹤").await;

    orca.rewind_transcript(ROOT, 1);
    let restarted = update(&mut client).await;
    assert_eq!((restarted["reset"].as_bool(), texts(&restarted)), (Some(true), vec!["一".to_owned()]));

    let resumed = open(&mut client, Some(&opened["cursor"])).await;
    assert_eq!((resumed["reset"].as_bool(), texts(&resumed)), (Some(true), vec!["一".to_owned()]));
}

#[tokio::test]
async fn the_path_is_given_only_when_the_id_finds_nothing_and_is_the_one_orca_gave() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "一");
    let (_service, mut client) = app(&orca).await;
    open(&mut client, None).await;
    wait_until(|| orca.transcript_viewers() == 1, "開始追蹤").await;
    let paths = |orca: &FakeOrca| -> Vec<Value> {
        let requests = orca.requests("nativeChat.readSession").into_iter().chain(orca.requests("nativeChat.subscribe"));
        requests.map(|request| request["params"]["transcriptPath"].clone()).collect()
    };
    assert_eq!(paths(&orca), [Value::Null, Value::Null]);

    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "一");
    orca.rename_transcript(ROOT);
    let (_service, mut client) = app(&orca).await;
    assert_eq!(texts(&open(&mut client, None).await), ["一"]);
    orca.say_in_terminal(ROOT, "assistant", "二");
    assert_eq!(texts(&update(&mut client).await), ["二"]);
    let path = json!("/Users/demo/.claude/projects/seed-list/provider-root-t.jsonl");
    assert_eq!(paths(&orca), [Value::Null, path.clone(), path]);
}

#[tokio::test]
async fn nothing_is_followed_unless_a_conversation_is_open() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "一");
    let (_service, mut client) = app(&orca).await;
    reference(&mut client).await;
    assert_eq!(orca.requests("nativeChat.subscribe").len(), 0);

    open(&mut client, None).await;
    wait_until(|| orca.transcript_viewers() == 1, "開始追蹤").await;
    drop(client);

    wait_until(|| orca.transcript_viewers() == 0, "停止追蹤").await;
}

#[tokio::test]
async fn the_same_conversation_is_read_again_after_orca_restarts() {
    let mut orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "重啟前");
    let (_service, mut client) = app(&orca).await;
    let opened = open(&mut client, None).await;

    orca.stop().await;
    assert_eq!(client.receive().await["ended"], "unreadable");
    orca.say_in_terminal(ROOT, "assistant", "重啟後");
    orca.renew_handle(PANE_KEY, "term_2");
    orca.listen().await;

    let resumed = open(&mut client, Some(&opened["cursor"])).await;
    assert_eq!((resumed["reset"].as_bool(), texts(&resumed)), (Some(false), vec!["重啟後".to_owned()]));
}

#[tokio::test]
async fn a_conversation_first_read_from_another_host_version_is_read_again_from_the_start() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "更新前");
    let (_service, mut client) = app(&orca).await;
    let opened = open(&mut client, None).await;
    let position = opened["cursor"].as_str().unwrap().rsplit('~').next().unwrap();

    for cursor in [position.to_owned(), format!("0.31.0-beta.121~{position}")] {
        let page = open(&mut client, Some(&json!(cursor))).await;

        assert_eq!((page["reset"].as_bool(), texts(&page)), (Some(true), vec!["更新前".to_owned()]), "{cursor}");
    }
}

#[tokio::test]
async fn a_message_too_large_to_push_is_read_again_in_full() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "一");
    let (_service, mut client) = app(&orca).await;
    open(&mut client, None).await;
    wait_until(|| orca.transcript_viewers() == 1, "開始追蹤").await;

    let large = json!({"id": "large", "role": "assistant", "blocks": [{"type": "text", "text": "很長的回覆"}], "timestamp": null, "source": "transcript"});
    orca.say_too_much_in_terminal(ROOT, large);
    let restarted = update(&mut client).await;
    orca.say_in_terminal(ROOT, "user", "下一句");
    let next = update(&mut client).await;

    assert_eq!(
        (restarted["reset"].as_bool(), texts(&restarted)),
        (Some(true), vec!["一".to_owned(), "很長的回覆".to_owned()])
    );
    assert_eq!((next["reset"].as_bool(), texts(&next)), (Some(false), vec!["下一句".to_owned()]));
}

#[tokio::test]
async fn a_row_that_can_still_change_is_sent_again_under_the_same_id() {
    let orca = orca_with_a_named_terminal().await;
    let row = |id: &str, offset: u64, text: &str| json!({"id": id, "role": "assistant", "blocks": [{"type": "text", "text": text}], "timestamp": 1, "source": "transcript", "transcriptOffset": offset});
    orca.write_transcript(ROOT, row("a", 1, "寫好了"));
    orca.write_transcript(ROOT, row("b", 2, "寫到一半"));
    let (_service, mut client) = app(&orca).await;
    let opened = open(&mut client, None).await;
    wait_until(|| orca.transcript_viewers() == 1, "開始追蹤").await;

    orca.revise_in_terminal(ROOT, 0, "寫好了");
    orca.revise_in_terminal(ROOT, 1, "寫完了");
    let changed = update(&mut client).await;
    assert_eq!((messages(&changed)[0]["id"].as_str(), texts(&changed)), (Some("b"), vec!["寫完了".to_owned()]));

    let resumed = open(&mut client, Some(&opened["cursor"])).await;
    assert_eq!(
        (resumed["reset"].as_bool(), texts(&resumed)),
        (Some(true), vec!["寫好了".to_owned(), "寫完了".to_owned()])
    );
}

#[tokio::test]
async fn clearing_between_two_lookups_is_still_a_new_conversation() {
    let orca = orca_with_a_named_terminal().await;
    orca.say_in_terminal(ROOT, "user", "清掉前");
    let (_service, mut client) = app(&orca).await;
    open(&mut client, None).await;

    orca.say_in_terminal("root-new", "user", "清掉後");
    orca.clear_terminal_after_the_next_list(PANE_KEY, "root-new");

    assert_eq!(client.receive().await["ended"], "replaced");
}

async fn skills(client: &mut TestClient) -> Value {
    let request = json!({"type": "slash.list", "request_id": "slash", "pane_id": PANE, "per_agent": true});
    client.request(request).await
}

fn home_with_a_claude_transcript() -> tempfile::TempDir {
    let home = tempfile::tempdir_in(crate::support::test_files_directory()).unwrap();
    let folder = home.path().join(".claude/projects/-Users-demo-Projects-seed-list");
    std::fs::create_dir_all(&folder).unwrap();
    let listing = json!({"type": "attachment", "attachment": {"type": "skill_listing", "names": ["seed-check"], "isInitial": true,
        "content": "- seed-check: Check the seeds"}});
    std::fs::write(folder.join(format!("provider-{ROOT}.jsonl")), format!("{listing}\n")).unwrap();
    home
}

/// 只在這段對話載入的 skill 寫在對話紀錄裡;檔名是 Agent 自己的識別碼,不是 Orca 的。
#[tokio::test]
async fn a_terminal_conversation_lists_the_skills_loaded_in_that_conversation() {
    let home = home_with_a_claude_transcript();
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"agent": "claude"}));
    orca.name_conversation(PANE_KEY);
    let (_service, mut client) = app_at(&orca, Some(home.path().to_owned())).await;
    agent_until(&mut client, |agent| can(agent, "read")).await;

    let reply = skills(&mut client).await;

    assert_eq!(reply["commands"][0]["name"], "seed-check", "{reply}");
}

/// Agent 在別台電腦上跑:這台主機的 skill 不是它的。
#[tokio::test]
async fn a_conversation_on_another_computer_has_no_skill_list() {
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"hostId": "studio-mac"}));
    let (_service, mut client) = app(&orca).await;

    assert_eq!(skills(&mut client).await["code"], "agent_action_unsupported");
}

/// 對話紀錄的位置是 Orca 說的那個檔案。
async fn progress_of_a_terminal(agent: &str, lines: &str) -> Value {
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"agent": agent}));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conversation.jsonl");
    std::fs::write(&path, lines).unwrap();
    orca.change_agent_status(
        PANE_KEY,
        json!({"agentType": agent, "providerSession": {"key": "session_id", "id": format!("provider-{ROOT}"), "transcriptPath": path}}),
    );
    orca.write_transcript(
        ROOT,
        json!({"id": "1", "role": "user", "blocks": [{"type": "text", "text": "哈囉"}], "timestamp": 1_767_225_600_000_u64}),
    );
    let (_service, mut client) = app(&orca).await;
    open(&mut client, None).await["progress"].clone()
}

async fn context_of_a_terminal(agent: &str, lines: &str) -> Value {
    progress_of_a_terminal(agent, lines).await["context"].clone()
}

#[tokio::test]
async fn a_terminal_lists_the_todos_of_its_transcript_even_without_a_count() {
    assert_eq!(
        progress_of_a_terminal("codex", &codex_plan(&json!([{"step": "寫測試", "status": "in_progress"}]))).await,
        json!({"todos": [{"text": "寫測試", "status": "in_progress"}], "todos_known": true})
    );
}

fn codex_count(total: i64, window: i64) -> String {
    format!(
        "{}\n",
        json!({"type": "event_msg", "payload": {"type": "token_count", "info": {"last_token_usage": {"total_tokens": total}, "model_context_window": window}}})
    )
}

#[tokio::test]
async fn a_codex_terminal_computes_context_from_its_own_transcript() {
    assert_eq!(
        context_of_a_terminal("codex", &codex_count(5_000, 272_000)).await,
        json!({"tokens": 5_000, "limit": 272_000})
    );
}

#[tokio::test]
async fn a_claude_terminal_computes_context_from_its_own_transcript() {
    let line = json!({"type": "assistant", "uuid": "a1", "message": {"role": "assistant", "model": "claude-opus-5-6", "content": [],
        "usage": {"input_tokens": 10, "cache_creation_input_tokens": 20, "cache_read_input_tokens": 30, "output_tokens": 40}}});
    let context = context_of_a_terminal("claude", &format!("{line}\n")).await;
    assert_eq!(context["tokens"], 100, "{context}");
}

#[tokio::test]
async fn an_open_terminal_conversation_follows_the_count_written_after_it_was_opened() {
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"agent": "codex"}));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conversation.jsonl");
    std::fs::write(&path, codex_count(5_000, 272_000)).unwrap();
    orca.change_agent_status(
        PANE_KEY,
        json!({"agentType": "codex", "providerSession": {"key": "session_id", "id": format!("provider-{ROOT}"), "transcriptPath": path}}),
    );
    orca.write_transcript(
        ROOT,
        json!({"id": "1", "role": "user", "blocks": [{"type": "text", "text": "哈囉"}], "timestamp": 1_767_225_600_000_u64}),
    );
    let (_service, mut client) = app(&orca).await;
    open(&mut client, None).await;

    let mut transcript = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut transcript, codex_count(9_000, 272_000).as_bytes()).unwrap();

    let page = update(&mut client).await;
    assert_eq!(page["progress"]["context"], json!({"tokens": 9_000, "limit": 272_000}), "{page}");
}

fn codex_plan(plan: &Value) -> String {
    let arguments = json!({"plan": plan}).to_string();
    let line = json!({"type": "response_item", "payload": {"type": "function_call", "name": "update_plan", "arguments": arguments}});
    format!("{line}\n")
}

#[tokio::test]
async fn an_open_terminal_conversation_follows_its_todos_until_they_are_cleared() {
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"agent": "codex"}));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conversation.jsonl");
    let call = json!({"type": "response_item", "payload": {"type": "function_call", "name": "exec_command", "arguments": "{}"}});
    std::fs::write(&path, format!("{call}\n")).unwrap();
    orca.change_agent_status(
        PANE_KEY,
        json!({"agentType": "codex", "providerSession": {"key": "session_id", "id": format!("provider-{ROOT}"), "transcriptPath": path}}),
    );
    orca.write_transcript(
        ROOT,
        json!({"id": "1", "role": "user", "blocks": [{"type": "text", "text": "哈囉"}], "timestamp": 1_767_225_600_000_u64}),
    );
    let (_service, mut client) = app(&orca).await;
    assert_eq!(open(&mut client, None).await["progress"], json!({"todos_known": true}), "還沒列");

    let mut transcript = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    for (plan, listed) in [
        (
            json!([{"step": "用 ghp_abcdefghijklmnopqrstuvwxyz0123456789 測", "status": "completed"}]),
            json!([{"text": "用 [REDACTED] 測", "status": "completed"}]),
        ),
        (json!([]), json!([])),
    ] {
        std::io::Write::write_all(&mut transcript, codex_plan(&plan).as_bytes()).unwrap();
        assert_eq!(update(&mut client).await["progress"]["todos"], listed);
    }
}

fn claude_task(call: &str, name: &str, input: &Value, result: &Value) -> String {
    let asked = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": call, "name": name, "input": input}]}});
    let answered = json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": "好"}]},
        "toolUseResult": result});
    format!("{asked}\n{answered}\n")
}

#[tokio::test]
async fn claude_tasks_in_a_terminal_go_away_once_they_are_uncertain() {
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"agent": "claude"}));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conversation.jsonl");
    let created = claude_task(
        "a",
        "TaskCreate",
        &json!({"subject": "寫測試"}),
        &json!({"task": {"id": "1", "subject": "寫測試"}}),
    );
    std::fs::write(&path, created).unwrap();
    orca.change_agent_status(
        PANE_KEY,
        json!({"agentType": "claude", "providerSession": {"key": "session_id", "id": format!("provider-{ROOT}"), "transcriptPath": path}}),
    );
    orca.write_transcript(
        ROOT,
        json!({"id": "1", "role": "user", "blocks": [{"type": "text", "text": "哈囉"}], "timestamp": 1_767_225_600_000_u64}),
    );
    let (_service, mut client) = app(&orca).await;
    assert_eq!(
        open(&mut client, None).await["progress"],
        json!({"todos": [{"text": "寫測試", "status": "pending"}]})
    );

    let changed = claude_task(
        "b",
        "TaskUpdate",
        &json!({"taskId": "8", "status": "completed"}),
        &json!({"success": true, "taskId": "8", "updatedFields": ["status"], "statusChange": {"from": "pending", "to": "completed"}}),
    );
    let mut transcript = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut transcript, changed.as_bytes()).unwrap();
    assert_eq!(update(&mut client).await["progress"], json!({"todos_known": false}));
}

/// 開著時讀到 5,000,接著對話紀錄變成 `rewritten`、Orca 回報倒帶:回傳開啟與重來的兩頁。
async fn context_across_a_restart(rewritten: &str) -> (Value, Value) {
    let orca = orca_with_a_named_terminal().await;
    orca.change_row(ROOT, json!({"agent": "codex"}));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conversation.jsonl");
    std::fs::write(&path, codex_count(5_000, 272_000)).unwrap();
    orca.change_agent_status(
        PANE_KEY,
        json!({"agentType": "codex", "providerSession": {"key": "session_id", "id": format!("provider-{ROOT}"), "transcriptPath": path}}),
    );
    for id in ["1", "2"] {
        orca.write_transcript(
            ROOT,
            json!({"id": id, "role": "user", "blocks": [{"type": "text", "text": id}], "timestamp": 1_767_225_600_000_u64}),
        );
    }
    let (_service, mut client) = app(&orca).await;
    let opened = open(&mut client, None).await;
    std::fs::write(&path, rewritten).unwrap();

    orca.rewind_transcript(ROOT, 1);
    (opened, update(&mut client).await)
}

#[tokio::test]
async fn a_restarted_terminal_conversation_forgets_the_old_context() {
    let (opened, restarted) = context_across_a_restart("{\"type\":\"session_meta\",\"payload\":{}}\n").await;

    assert_eq!(opened["progress"]["context"], json!({"tokens": 5_000, "limit": 272_000}), "{opened}");
    assert_eq!(
        (restarted["reset"].as_bool(), &restarted["progress"]),
        (Some(true), &Value::Null),
        "{restarted}"
    );
}

#[tokio::test]
async fn a_restarted_terminal_conversation_still_shows_a_count_that_did_not_change() {
    let (_, restarted) = context_across_a_restart(&codex_count(5_000, 272_000)).await;

    assert_eq!(restarted["progress"]["context"], json!({"tokens": 5_000, "limit": 272_000}), "{restarted}");
}

#[tokio::test]
async fn a_terminal_without_a_count_in_its_transcript_shows_no_context() {
    assert_eq!(
        context_of_a_terminal("codex", "{\"type\":\"session_meta\",\"payload\":{}}\n").await,
        Value::Null
    );
}

#[tokio::test]
async fn a_silent_reply_in_a_terminal_chat_is_quiet_or_left_out() {
    for (reads_agent_messages, expected) in [(true, vec![json!({"type": "quiet"})]), (false, Vec::new())] {
        let orca = orca_with_a_named_terminal().await;
        orca.say_in_terminal(ROOT, "assistant", "NO_REPLY");
        let service = start_service_paired_with_orca(unique_socket(), &orca, None, None).await;
        let mut client = TestClient::connect(&service).await;
        let hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0",
            "accepts_agent_sources": true, "accepts_herdr_state": true, "accepts_agent_messages": reads_agent_messages});
        assert_eq!(client.request(hello).await["type"], "welcome");

        let page = open(&mut client, None).await;

        let parts: Vec<Value> = messages(&page).iter().map(|message| message["parts"][0].clone()).collect();
        assert_eq!(parts, expected, "{page}");
    }
}

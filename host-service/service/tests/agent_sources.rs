//! 多個 Agent 來源合成一份清單(raychiutw/purrdr.host#446、ADR-0042):以記憶體來源與假 herdr 從 WebSocket 驗證。

use crate::support;

use std::sync::Arc;

use purrdr_host_service::agent_source::{SourceSession, Unavailable};
use purrdr_host_service::herdr_socket::HerdrSocket;
use purrdr_host_service::protocol::{AgentCapability, AgentSession, AgentStatus};
use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::frozen_protocol::Frozen;
use support::memory_source::{MemorySource, session};
use support::{
    AgentSourceServiceOptions, FakeHerdr, HANG_LIMIT, TestClient, TestHostService, patient_herdr_requests, recorded, start_service_with_agent_sources,
    unique_socket,
};

async fn herdr() -> FakeHerdr {
    FakeHerdr::start(vec![
        ("ping", recorded("ping.ndjson")),
        ("session.snapshot", recorded("session.snapshot.ndjson")),
        ("events.subscribe", recorded("events.subscribe.started.ndjson")),
    ])
    .await
}

async fn service(herdr: &FakeHerdr, sources: &[&Arc<MemorySource>]) -> TestHostService {
    service_with(herdr.socket.clone(), sources, TranscriptEnvironment::default()).await
}

async fn service_with(socket: HerdrSocket, sources: &[&Arc<MemorySource>], transcripts: TranscriptEnvironment) -> TestHostService {
    start_service_with_agent_sources(
        socket,
        AgentSourceServiceOptions {
            agent_sources: sources.iter().map(|source| (*source).clone() as _).collect(),
            transcripts,
        },
    )
    .await
}

fn hello(accepts_agent_sources: bool) -> Value {
    let mut hello = json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0"});
    if accepts_agent_sources {
        hello["accepts_agent_sources"] = json!(true);
        hello["accepts_herdr_state"] = json!(true);
    }
    hello
}

async fn app(service: &TestHostService) -> TestClient {
    let mut client = TestClient::connect(service).await;
    let welcome = client.request(hello(true)).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    client
}

async fn list(client: &mut TestClient) -> Value {
    let reply = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
    assert_eq!(reply["type"], "agents.list.result", "{reply}");
    reply
}

async fn list_until(client: &mut TestClient, condition: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let reply = list(client).await;
        if condition(&reply) {
            return reply;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("清單沒有變成預期的樣子:{}", list(client).await);
}

fn agent<'a>(list: &'a Value, pane_id: &str) -> Option<&'a Value> {
    list["agents"].as_array().unwrap().iter().find(|agent| agent["pane_id"] == pane_id)
}

fn herdr_agents(list: &Value) -> Vec<&Value> {
    list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|agent| agent.get("source").is_none())
        .collect()
}

#[tokio::test]
async fn an_app_that_accepts_agent_sources_sees_every_source_in_one_list() {
    let herdr = herdr().await;
    let orca = MemorySource::new(
        "orca",
        "Orca",
        vec![SourceSession {
            status: AgentStatus::Blocked,
            session: Some(AgentSession {
                source: "orca".into(),
                agent: "claude".into(),
                kind: "id".into(),
                value: "s-1".into(),
            }),
            capabilities: vec![AgentCapability::Read, AgentCapability::Send],
            ..session("chat-1")
        }],
    );
    let other = MemorySource::new(
        "other",
        "別的工具",
        vec![SourceSession {
            conversation: None,
            title: None,
            capabilities: vec![AgentCapability::Terminal],
            ..session("pane-1")
        }],
    );
    let service = service(&herdr, &[&orca, &other]).await;
    let mut client = app(&service).await;

    let list = list_until(&mut client, |list| list["agent_sources"].as_array().is_some_and(|sources| sources.len() == 2)).await;

    assert_eq!(herdr_agents(&list).len(), 3, "{list}");
    let chat = agent(&list, "orca:chat-1").unwrap();
    let reference = chat["conversation"].as_str().unwrap();
    assert!(!reference.contains("chat-1"), "參照不可透露來源自己的識別碼:{reference}");
    assert_eq!(
        chat,
        &json!({"pane_id": "orca:chat-1", "workspace_id": "", "tab_id": "", "agent": "claude", "status": "blocked",
                "title": "對話 chat-1", "title_is_default": false, "session_title": "對話 chat-1", "cwd": "/Users/demo/Projects/seed-list",
                "session": {"source": "orca", "agent": "claude", "kind": "id", "value": "s-1"},
                "source": "orca", "source_name": "Orca", "capabilities": ["read", "send"], "conversation": reference})
    );
    assert_eq!(
        agent(&list, "other:pane-1").unwrap(),
        &json!({"pane_id": "other:pane-1", "workspace_id": "", "tab_id": "", "agent": "claude", "status": "idle", "title_is_default": true,
                "cwd": "/Users/demo/Projects/seed-list", "source": "other", "source_name": "別的工具", "capabilities": ["terminal"]})
    );
    assert_eq!(
        list["agent_sources"],
        json!([{"id": "orca", "name": "Orca", "state": "available"}, {"id": "other", "name": "別的工具", "state": "available"}])
    );
    assert_eq!(list.get("herdr_state"), None);
}

#[tokio::test]
async fn an_app_without_the_flag_gets_byte_for_byte_the_same_replies_as_a_herdr_only_host() {
    let herdr = herdr().await;
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    orca.not_configured();
    let service = service(&herdr, &[&orca]).await;
    let mut watching = app(&service).await;
    let mut before = Vec::new();
    let mut after = Vec::new();

    for replies in [&mut before, &mut after] {
        for frozen in [Frozen("0.55"), Frozen("0.56")] {
            let mut client = TestClient::connect(&service).await;
            for request in ["client.hello.json", "client.agents-list.json"] {
                client.send(frozen.example(request)).await;
                let reply = client.receive_text(std::time::Duration::from_secs(60)).await;
                frozen.assert_app_can_decode(&serde_json::from_str(&reply).unwrap(), request);
                replies.push(reply);
            }
        }
        orca.available(vec![session("chat-1")]);
        list_until(&mut watching, |list| list.get("agent_sources").is_some()).await;
    }

    assert_eq!(before, after);
    assert!(
        before.iter().all(|reply| !reply.contains("agent_sources") && !reply.contains("orca")),
        "{before:?}"
    );
}

#[tokio::test]
async fn with_no_other_source_configured_the_flag_only_adds_the_feature_name() {
    let herdr = herdr().await;
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    orca.not_configured();
    let service = service(&herdr, &[&orca]).await;
    let mut old = TestClient::connect(&service).await;
    let mut new = TestClient::connect(&service).await;

    let old_welcome = old.request(hello(false)).await;
    let mut new_welcome = new
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true, "accepts_agent_source_controls": true}))
        .await;

    let features = new_welcome["features"].as_array_mut().unwrap();
    let added = [
        "agent_sources",
        "agent_terminal_fit",
        "agent_source_usage",
        "agent_source_controls",
        "agent_source_create",
        "agent_source_create_chat",
        "agent_background_work",
    ];
    assert!(added.iter().all(|name| features.contains(&json!(name))));
    features.retain(|feature| !added.iter().any(|name| feature == name));
    assert_eq!(new_welcome, old_welcome);
    assert_eq!(list(&mut new).await, list(&mut old).await);
}

#[tokio::test]
async fn a_source_that_goes_down_keeps_its_sessions_as_unusable_and_leaves_the_others_alone() {
    let herdr = herdr().await;
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    let other = MemorySource::new("other", "別的工具", vec![session("chat-2")]);
    let service = service(&herdr, &[&orca, &other]).await;
    let mut client = app(&service).await;
    let healthy = list_until(&mut client, |list| list["agent_sources"].as_array().is_some_and(|sources| sources.len() == 2)).await;

    for (why, state) in [
        (Unavailable::NotRunning, "not_running"),
        (Unavailable::ReconnectRequired, "reconnect_required"),
        (Unavailable::UnsupportedVersion, "unsupported_version"),
    ] {
        orca.unavailable(why);
        let list = list_until(&mut client, |list| list["agent_sources"][0]["state"] == state).await;

        let lost = agent(&list, "orca:chat-1").unwrap();
        assert_eq!(lost["status"], "unknown");
        assert_eq!(lost["capabilities"], json!([]));
        assert_eq!(lost.get("conversation"), None);
        assert_eq!(agent(&list, "other:chat-2"), agent(&healthy, "other:chat-2"));
        assert_eq!(herdr_agents(&list), herdr_agents(&healthy));
    }
}

#[tokio::test]
async fn a_source_that_comes_back_replaces_its_whole_list() {
    let herdr = herdr().await;
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1"), session("chat-2")]);
    let service = service(&herdr, &[&orca]).await;
    let mut client = app(&service).await;
    let first = list_until(&mut client, |list| agent(list, "orca:chat-2").is_some()).await;

    orca.unavailable(Unavailable::NotRunning);
    list_until(&mut client, |list| list["agent_sources"][0]["state"] == "not_running").await;
    orca.available(vec![session("chat-2"), session("chat-3")]);
    let list = list_until(&mut client, |list| list["agent_sources"][0]["state"] == "available").await;

    assert_eq!(agent(&list, "orca:chat-1"), None);
    assert_eq!(agent(&list, "orca:chat-2"), agent(&first, "orca:chat-2"), "同一段對話的參照在同一條連線上不變");
    assert!(agent(&list, "orca:chat-3").is_some());
}

#[tokio::test]
async fn a_status_the_source_cannot_tell_is_unknown() {
    let herdr = herdr().await;
    let orca = MemorySource::new(
        "orca",
        "Orca",
        vec![
            SourceSession {
                status: AgentStatus::Unknown,
                ..session("chat-1")
            },
            SourceSession {
                status: AgentStatus::Unrecognized,
                ..session("chat-2")
            },
        ],
    );
    let service = service(&herdr, &[&orca]).await;
    let mut client = app(&service).await;

    let list = list_until(&mut client, |list| agent(list, "orca:chat-1").is_some()).await;

    assert_eq!(agent(&list, "orca:chat-1").unwrap()["status"], "unknown");
    assert_eq!(agent(&list, "orca:chat-2").unwrap()["status"], "unknown");
}

#[tokio::test]
async fn other_sources_stay_usable_when_herdr_cannot_be_reached() {
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let mut client = app(&service).await;

    let list = list_until(&mut client, |list| agent(list, "orca:chat-1").is_some()).await;

    assert_ne!(list["herdr_state"], "ready");
    assert!(list["herdr_state"].is_string(), "{list}");
    assert_eq!(list["agents"].as_array().unwrap().len(), 1);
    assert_eq!(list["workspaces"], json!([]));

    let mut old = TestClient::connect(&service).await;
    assert_eq!(old.request(hello(false)).await["code"], "herdr_unavailable");

    // 來源拿掉後,沒裝 herdr 的主機是空清單,不是錯誤(#543)。
    orca.not_configured();
    let without_sources = list_until(&mut client, |list| list.get("agent_sources").is_none()).await;
    assert_eq!(without_sources["type"], "agents.list.result", "{without_sources}");
    assert_eq!(without_sources["agents"], json!([]), "{without_sources}");
}

#[tokio::test]
async fn a_session_whose_identifier_an_app_could_not_send_back_is_left_out() {
    let herdr = herdr().await;
    let orca = MemorySource::new("orca", "Orca", vec![session("有 空格"), session(&"x".repeat(200)), session("chat-1")]);
    let service = service(&herdr, &[&orca]).await;
    let mut client = app(&service).await;

    let list = list_until(&mut client, |list| agent(list, "orca:chat-1").is_some()).await;

    assert_eq!(list["agents"].as_array().unwrap().len(), 4, "{list}");
}

fn subscribe(events: &[&str]) -> Value {
    let subscriptions: Vec<Value> = events.iter().map(|event| json!({"event": event})).collect();
    json!({"type": "events.subscribe", "request_id": "subscribe", "stream_id": "sources", "subscriptions": subscriptions})
}

#[tokio::test]
async fn changes_in_other_sources_are_pushed_even_without_herdr() {
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let mut client = app(&service).await;
    list_until(&mut client, |list| agent(list, "orca:chat-1").is_some()).await;

    let subscribed = client.request(subscribe(&["agent_sources.changed"])).await;
    assert_eq!(subscribed["type"], "events.subscribe.result", "{subscribed}");
    let changed = json!({"type": "events.event", "stream_id": "sources", "event": "agent_sources.changed"});

    orca.change(SourceSession {
        status: AgentStatus::Working,
        ..session("chat-1")
    });
    assert_eq!(client.receive().await, changed);
    assert_eq!(agent(&list(&mut client).await, "orca:chat-1").unwrap()["status"], "working");

    orca.remove("chat-1");
    assert_eq!(client.receive().await, changed);
    assert_eq!(agent(&list(&mut client).await, "orca:chat-1"), None);

    orca.unavailable(Unavailable::NotRunning);
    assert_eq!(client.receive().await, changed);

    client
        .request(json!({"type": "events.unsubscribe", "request_id": "unsubscribe", "stream_id": "sources"}))
        .await;
    orca.available(vec![session("chat-1")]);
    let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
    assert_eq!(list["type"], "agents.list.result", "取消後不再推送:{list}");
}

#[tokio::test]
async fn source_changes_need_the_flag_and_a_stream_of_their_own() {
    let _patient = patient_herdr_requests();
    let herdr = herdr().await;
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    let service = service(&herdr, &[&orca]).await;
    let mut client = app(&service).await;

    let mixed = client.request(subscribe(&["agent_sources.changed", "workspace.created"])).await;
    assert_eq!(mixed["code"], "invalid_message");
    assert_eq!(herdr.count("events.subscribe"), 0);

    let mut old = TestClient::connect(&service).await;
    old.request(hello(false)).await;
    old.request(subscribe(&["agent_sources.changed"])).await;
    herdr.wait_for_request("events.subscribe", 1, "沒帶旗標的照舊交給 herdr").await;
    orca.change(session("chat-2"));
    list_until(&mut client, |list| agent(list, "orca:chat-2").is_some()).await;
    let next = old.request(json!({"type": "agents.list", "request_id": "list"})).await;
    assert_eq!(next["type"], "agents.list.result", "沒帶旗標的收不到其他來源的事件:{next}");
}

async fn reference(client: &mut TestClient, pane_id: &str) -> String {
    let list = list_until(client, |list| agent(list, pane_id).is_some_and(|agent| agent["conversation"].is_string())).await;
    agent(&list, pane_id).unwrap()["conversation"].as_str().unwrap().to_owned()
}

fn open(conversation: &str, stream_id: &str, limit: usize) -> Value {
    json!({"type": "conversation.open", "request_id": "open", "stream_id": stream_id, "conversation": conversation, "limit": limit})
}

fn older(conversation: &str, cursor: &str) -> Value {
    json!({"type": "conversation.older", "request_id": "older", "conversation": conversation, "cursor": cursor, "limit": 10})
}

fn previews(entries: Value) -> Value {
    json!({"type": "conversation.previews", "request_id": "previews", "entries": entries})
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{page}"))
        .iter()
        .map(|text| {
            serde_json::from_str::<Value>(text.as_str().unwrap()).unwrap()["parts"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn talking() -> Arc<MemorySource> {
    let orca = MemorySource::new("orca", "Orca", vec![session("chat-1")]);
    orca.say("conversation-chat-1", "user", "第一句");
    orca.say("conversation-chat-1", "assistant", "第二句");
    orca.say("conversation-chat-1", "assistant", "**第三句**");
    orca
}

#[tokio::test]
async fn a_conversation_of_another_source_is_read_followed_and_paged_by_its_reference() {
    let orca = talking();
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let read_only = service.pair_device("唯讀", true).device_token;
    let mut client = TestClient::connect_with_token(&service, Some(&read_only)).await;
    client.request(hello(true)).await;
    let conversation = reference(&mut client, "orca:chat-1").await;

    let opened = client.request(open(&conversation, "c1", 2)).await;
    assert_eq!(opened["type"], "conversation.open.result", "{opened}");
    assert_eq!(opened["stream_id"], "c1");
    assert_eq!(opened["page"]["reset"], true);
    assert_eq!(texts(&opened["page"]), ["第二句", "**第三句**"]);

    let page = client.request(older(&conversation, opened["page"]["older_cursor"].as_str().unwrap())).await;
    assert_eq!(page["type"], "conversation.older.result", "{page}");
    assert_eq!(texts(&page["page"]), ["第一句"]);

    orca.say("conversation-chat-1", "assistant", "第四句");
    let update = client.receive().await;
    assert_eq!(update["type"], "conversation.update");
    assert_eq!(update["stream_id"], "c1");
    assert_eq!(texts(&update["page"]), ["第四句"]);

    let closed = client
        .request(json!({"type": "conversation.close", "request_id": "close", "stream_id": "c1"}))
        .await;
    assert_eq!(closed["type"], "conversation.close.result");
    orca.say("conversation-chat-1", "assistant", "第五句");

    let mut resumed = open(&conversation, "c1", 2);
    resumed["cursor"] = update["page"]["cursor"].clone();
    let resumed = client.request(resumed).await;
    assert_eq!(resumed["page"]["reset"], false, "{resumed}");
    assert_eq!(texts(&resumed["page"]), ["第五句"]);
}

#[tokio::test]
async fn previews_of_another_source_come_from_its_latest_messages() {
    let orca = talking();
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let mut client = app(&service).await;
    let conversation = reference(&mut client, "orca:chat-1").await;

    let first = client
        .request(previews(
            json!([{"key": "a", "conversation": conversation}, {"key": "b", "conversation": "0".repeat(32)}]),
        ))
        .await;
    assert_eq!(first["type"], "conversation.previews.result", "{first}");
    let version = first["previews"][0]["version"].clone();
    assert_eq!(
        first["previews"],
        json!([{"key": "a", "change": "whole", "version": version, "text": "第三句", "date": "2026-12-23T01:00:03.000Z", "is_from_user": false,
                "may_contain_secret": false}])
    );

    let entries = json!([{"key": "a", "conversation": conversation, "known_version": version}]);
    let second = client.request(previews(entries.clone())).await;
    assert_eq!(second["previews"], json!([{"key": "a", "change": "unchanged", "version": version}]));

    orca.say("conversation-chat-1", "user", "換我說");
    let third = client.request(previews(entries)).await;
    assert_eq!(third["previews"][0]["text"], "換我說");
    assert_eq!(third["previews"][0]["is_from_user"], true);
}

#[tokio::test]
async fn a_reference_is_accepted_only_on_the_connection_that_can_see_the_conversation() {
    let orca = talking();
    orca.say("conversation-b", "user", "換過的對話");
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let mut client = app(&service).await;
    let conversation = reference(&mut client, "orca:chat-1").await;
    let mut other = app(&service).await;
    let others_own = reference(&mut other, "orca:chat-1").await;
    assert_ne!(conversation, others_own);
    let mut never_listed = app(&service).await;
    let mut without_flag = TestClient::connect(&service).await;
    without_flag
        .request(json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_herdr_state": true}))
        .await;

    let guesses = [
        conversation.clone(),
        "0".repeat(32),
        String::new(),
        "orca:chat-1".to_owned(),
        "chat-1".to_owned(),
        "conversation-chat-1".to_owned(),
    ];
    for guess in &guesses {
        for refused in [&mut other, &mut never_listed, &mut without_flag] {
            assert_eq!(refused.request(open(guess, "c1", 10)).await["code"], "transcript_not_allowed", "{guess}");
            assert_eq!(refused.request(older(guess, "1")).await["code"], "transcript_not_allowed", "{guess}");
            assert_eq!(
                refused.request(previews(json!([{"key": "a", "conversation": guess}]))).await["previews"],
                json!([]),
                "{guess}"
            );
        }
    }
    assert_eq!(client.request(open(&conversation, "c1", 10)).await["type"], "conversation.open.result");

    orca.change(SourceSession {
        conversation: Some("conversation-b".to_owned()),
        ..session("chat-1")
    });
    list_until(&mut other, |list| agent(list, "orca:chat-1").unwrap()["conversation"] != others_own.as_str()).await;
    assert_eq!(client.receive().await["ended"], "replaced");
    assert_eq!(
        client.request(open(&conversation, "c2", 10)).await["code"],
        "transcript_not_allowed",
        "換了一段對話,舊參照過期"
    );
    let current = reference(&mut client, "orca:chat-1").await;
    assert_eq!(texts(&client.request(open(&current, "c2", 10)).await["page"]), ["換過的對話"]);

    orca.change(SourceSession {
        conversation: Some("conversation-b".to_owned()),
        capabilities: Vec::new(),
        ..session("chat-1")
    });
    let list = list_until(&mut other, |list| agent(list, "orca:chat-1").unwrap()["capabilities"] == json!([])).await;
    assert_eq!(agent(&list, "orca:chat-1").unwrap().get("conversation"), None);
    assert_eq!(
        client.request(older(&current, "1")).await["code"],
        "transcript_not_allowed",
        "收回讀對話能力後就不能讀"
    );

    orca.remove("chat-1");
    list_until(&mut other, |list| agent(list, "orca:chat-1").is_none()).await;
    assert_eq!(client.receive().await["ended"], "absent");
    assert_eq!(client.request(older(&current, "1")).await["code"], "transcript_not_allowed", "對話不在清單上了");
}

#[tokio::test]
async fn exactly_one_of_path_and_conversation_is_required() {
    let orca = talking();
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let mut client = app(&service).await;
    let conversation = reference(&mut client, "orca:chat-1").await;

    let mut both = open(&conversation, "c1", 10);
    both["path"] = json!("/tmp/a.jsonl");
    let mut neither = open(&conversation, "c1", 10);
    neither.as_object_mut().unwrap().remove("conversation");
    for request in [
        both,
        neither,
        previews(json!([{"key": "a"}])),
        previews(json!([{"key": "a", "conversation": conversation}, {"key": "b", "path": "/tmp/a.jsonl"}])),
        json!({"type": "transcript.previews", "request_id": "previews", "entries": [{"key": "a", "conversation": conversation}]}),
    ] {
        assert_eq!(client.request(request.clone()).await["code"], "invalid_message", "{request}");
    }
    assert_eq!(
        client.request(open(&conversation, "c1", 10)).await["type"],
        "conversation.open.result",
        "被拒的不佔用 stream_id"
    );
}

#[tokio::test]
async fn a_source_that_goes_down_ends_its_streams_and_its_references_work_again_afterwards() {
    let orca = talking();
    let service = service_with(unique_socket(), &[&orca], TranscriptEnvironment::default()).await;
    let mut client = app(&service).await;
    let conversation = reference(&mut client, "orca:chat-1").await;
    client.request(open(&conversation, "c1", 10)).await;

    orca.unavailable(Unavailable::NotRunning);
    let ended = client.receive().await;
    assert_eq!(ended["type"], "conversation.update", "{ended}");
    assert_eq!(ended["ended"], "unreadable");
    list_until(&mut client, |list| list["agent_sources"][0]["state"] == "not_running").await;
    assert_eq!(client.request(open(&conversation, "c2", 10)).await["code"], "agent_source_unavailable");

    orca.available(vec![session("chat-1")]);
    assert_eq!(reference(&mut client, "orca:chat-1").await, conversation);
    assert_eq!(client.request(open(&conversation, "c2", 10)).await["type"], "conversation.open.result");
}

#[tokio::test]
async fn a_source_that_never_answers_does_not_hold_up_herdr_conversations() {
    const SESSION: &str = "00000000-0000-0000-0000-000000000001";
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join(".claude/projects/-Users-demo-Projects-garden-journal");
    std::fs::create_dir_all(&folder).unwrap();
    let line = json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-23T01:00:00.000Z", "message": {"role": "user", "content": "herdr 的對話"}});
    std::fs::write(folder.join(format!("{SESSION}.jsonl")), format!("{line}\n")).unwrap();
    let herdr = herdr().await;
    let orca = talking();
    let transcripts = TranscriptEnvironment {
        home: Some(home.path().to_owned()),
        ..TranscriptEnvironment::default()
    };
    let service = service_with(herdr.socket.clone(), &[&orca], transcripts).await;
    let mut client = app(&service).await;
    let conversation = reference(&mut client, "orca:chat-1").await;
    orca.hang_reads();

    client.send(open(&conversation, "c1", 10)).await;
    client.send(older(&conversation, "1")).await;
    client.send(previews(json!([{"key": "a", "conversation": conversation}]))).await;
    let located = client
        .request(json!({"type": "transcript.locate", "request_id": "locate", "session": {"kind": "id", "value": SESSION}, "header": false}))
        .await;
    let opened = client
        .request(json!({"type": "conversation.open", "request_id": "herdr", "stream_id": "c2", "path": located["path"], "limit": 10}))
        .await;

    assert_eq!(opened["request_id"], "herdr", "{opened}");
    assert_eq!(texts(&opened["page"]), ["herdr 的對話"]);
}

async fn skills(client: &mut TestClient, pane_id: &str) -> Value {
    let request = json!({"type": "slash.list", "request_id": "slash", "pane_id": pane_id, "per_agent": true});
    client.request(request).await
}

/// 其他來源的對話列它自己的 Agent 看得到的 skill:種類與工作資料夾取自那個來源,不是 herdr。
#[tokio::test]
async fn a_source_conversation_lists_the_skills_of_its_own_agent_and_folder() {
    let root = tempfile::tempdir_in(support::test_files_directory()).unwrap();
    let base = std::path::PathBuf::from(std::fs::canonicalize(root.path()).unwrap().to_string_lossy().trim_start_matches(r"\\?\"));
    let (home, project) = (base.join("home"), base.join("garden"));
    for (folder, name) in [
        (home.join(".claude/skills"), "for-claude"),
        (home.join(".codex/skills"), "for-codex"),
        (home.join(".gemini/config/skills"), "for-antigravity"),
        (project.join(".claude/skills"), "garden-claude"),
        (project.join(".agents/skills"), "garden-shared"),
    ] {
        std::fs::create_dir_all(folder.join(name)).unwrap();
        std::fs::write(folder.join(name).join("SKILL.md"), format!("---\nname: {name}\ndescription: x\n---\n")).unwrap();
    }
    let chat = |key: &str, agent: &str| SourceSession {
        agent: Some(agent.to_owned()),
        cwd: Some(project.to_string_lossy().into_owned()),
        ..support::memory_source::session(key)
    };
    let orca = MemorySource::new(
        "orca",
        "Orca",
        vec![chat("a", "claude"), chat("b", "codex"), chat("c", "antigravity"), chat("d", "opencode")],
    );
    let herdr = herdr().await;
    let environment = TranscriptEnvironment {
        home: Some(home),
        ..TranscriptEnvironment::default()
    };
    let service = service_with(herdr.socket.clone(), &[&orca], environment).await;
    let mut client = TestClient::connect(&service).await;
    let welcome = client.request(hello(true)).await;

    for (pane_id, agent, expected) in [
        ("orca:a", "claude_code", vec!["garden-claude", "for-claude"]),
        ("orca:b", "codex", vec!["garden-shared", "for-codex"]),
        ("orca:c", "antigravity", vec!["garden-shared", "for-antigravity"]),
    ] {
        let reply = skills(&mut client, pane_id).await;
        assert_eq!(reply["type"], "slash.list.result", "{pane_id}:{reply}");
        let listed: Vec<&str> = reply["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!((reply["agent"].as_str(), listed), (Some(agent), expected), "{pane_id}");
    }

    assert!(welcome["features"].as_array().unwrap().contains(&json!("slash_list_sources")), "{welcome}");

    assert_eq!(skills(&mut client, "orca:gone").await["code"], "pane_changed");
    assert_eq!(skills(&mut client, "orca:d").await["code"], "agent_action_unsupported");
    orca.unavailable(Unavailable::NotRunning);
    let refused = async {
        loop {
            let reply = skills(&mut client, "orca:a").await;
            if reply["type"] == "error" {
                return reply;
            }
        }
    };
    let refused = tokio::time::timeout(HANG_LIMIT, refused).await.expect("來源離線後仍回清單");
    assert_eq!(refused["code"], "agent_source_unavailable");
    let mut older = TestClient::connect(&service).await;
    older.request(hello(false)).await;
    assert_eq!(skills(&mut older, "orca:a").await["code"], "agent_action_unsupported");
}

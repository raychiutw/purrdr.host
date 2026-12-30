//! 以 client 取得建議提示詞。對面是行程內真的主機服務,herdr 是假的,其他來源是虛構的工具。

use purrdr_relay_client::{Connection, Conversation, ConversationChange, ConversationId, SuggestionChange, Suggestions};
use serde_json::{Value, json};

use crate::relay_client_operations::{Home, herdr_with, panes, user};
use crate::relay_client_other_sources::{host_with, updated};
use crate::support::FakeHerdr;
use crate::support::memory_source::{MemorySource, session};
use crate::support::relay_host::{RelayHost, Way, within};

const RULE: &str = "────────────────────────────────────────";

fn screen(input: &str) -> Value {
    let text = format!("⏺ 測試都過了。\n\n{RULE}\n❯\u{a0}{input}\n{RULE}\n  Opus 5.5 | ledger | main\n");
    json!({"id": "", "result": {"type": "pane_read", "read": {"pane_id": "w1:p1", "source": "visible", "format": "ansi", "text": text, "truncated": false}}})
}

fn suggesting(text: &str) -> Value {
    screen(&format!("\u{1b}[2m{text}\u{1b}[0m"))
}

fn becomes(herdr: &FakeHerdr, listed: Value) {
    herdr.set_reply("session.snapshot", listed);
    herdr.push_event(json!({"event": "pane_agent_status_changed", "data": {"pane_id": "w1:p1", "agent_status": "changed"}}));
}

async fn next(suggestions: &mut Suggestions) -> SuggestionChange {
    within(suggestions.next()).await.expect("還開著")
}

fn suggested(text: &str) -> SuggestionChange {
    SuggestionChange::Suggested(text.to_owned())
}

async fn herdr_conversation(connection: &Connection) -> Conversation {
    let chat = within(connection.chats()).await.unwrap().remove(0);
    connection.conversation(&chat.conversation.unwrap())
}

async fn a_suggestion_in_herdr_is_read_while_someone_wants_it_and_nothing_is_sent(way: Way) {
    let home = Home::new();
    home.write(&user("u1", "跑測試"));
    let herdr = herdr_with(&[("w1:p1", "done")]).await;
    herdr.set_reply("pane.read", suggesting("commit 這次的改動"));
    let host = RelayHost::start_with(herdr, home.configure()).await;
    let connection = host.connect_read_only(way).await;
    let mut conversation = herdr_conversation(&connection).await;
    within(conversation.next()).await.unwrap().unwrap();
    assert_eq!(host.herdr.count("pane.read"), 0, "沒有人要就不讀畫面");

    let mut suggestions = conversation.suggestions();
    assert_eq!(next(&mut suggestions).await, suggested("commit 這次的改動"));

    becomes(&host.herdr, panes(&[("w1:p1", "working")]));
    assert_eq!(next(&mut suggestions).await, SuggestionChange::Withdrawn, "Agent 又開始做");
    host.herdr.set_reply("pane.read", suggesting("開 PR"));
    becomes(&host.herdr, panes(&[("w1:p1", "idle")]));
    assert_eq!(next(&mut suggestions).await, suggested("開 PR"));

    let mut replaced = panes(&[("w1:p1", "idle")]);
    replaced["result"]["snapshot"]["agents"][0]["agent_session"]["value"] = json!("another-session");
    becomes(&host.herdr, replaced);
    assert_eq!(next(&mut suggestions).await, SuggestionChange::Withdrawn, "Pane 裡換成另一段對話");

    let methods: Vec<String> = host
        .herdr
        .requests()
        .iter()
        .map(|request| request["method"].as_str().unwrap().to_owned())
        .collect();
    assert!(methods.iter().all(|method| !method.contains("send")), "{methods:?}");
    drop(conversation);
    assert_eq!(within(suggestions.next()).await, None, "對話放掉了");
}

async fn first_other_chat(connection: &Connection) -> ConversationId {
    let mut updates = connection.watch_other_chats();
    let chat = updated(&mut updates, |listed| !listed.chats.is_empty()).await.chats.remove(0);
    chat.conversation.unwrap()
}

async fn a_suggestion_of_another_source_is_got_the_same_way(way: Way) {
    let seeds = MemorySource::new("seedling", "Seedling 2", vec![session("chat-1")]);
    seeds.say("conversation-chat-1", "assistant", "做好了");
    seeds.suggest("conversation-chat-1", Some("澆水"));
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_read_only_including_other_sources(way).await;
    let id = first_other_chat(&connection).await;
    let mut conversation = connection.conversation(&id);
    let mut suggestions = conversation.suggestions();

    assert_eq!(next(&mut suggestions).await, suggested("澆水"));
    assert_eq!(next(&mut conversation.suggestions()).await, suggested("澆水"), "晚一點才要的也有");
    seeds.suggest("conversation-chat-1", Some("施肥"));
    assert_eq!(next(&mut suggestions).await, suggested("施肥"));
    seeds.suggest("conversation-chat-1", None);
    assert_eq!(next(&mut suggestions).await, SuggestionChange::Withdrawn);

    seeds.say("conversation-chat-1", "user", "先不用");
    let mut told = Vec::new();
    while told.last() != Some(&"m2".to_owned()) {
        match within(conversation.next()).await.unwrap().unwrap() {
            ConversationChange::Replaced { messages, .. } | ConversationChange::Newer(messages) => told.extend(messages.into_iter().map(|message| message.id)),
            ConversationChange::Older { .. } => panic!("沒有要較早的"),
        }
    }
    assert_eq!(told, ["m1", "m2"], "建議變了不影響訊息");
}

async fn a_conversation_without_suggestions_is_read_as_usual(way: Way) {
    let seeds = MemorySource::new("seedling", "Seedling 2", vec![session("chat-1")]);
    seeds.say("conversation-chat-1", "assistant", "做好了");
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let id = first_other_chat(&connection).await;
    let mut conversation = connection.conversation(&id);
    let mut suggestions = conversation.suggestions();

    let change = tokio::select! {
        change = within(conversation.next()) => change.unwrap().unwrap(),
        told = suggestions.next() => panic!("{told:?}"),
    };

    assert!(matches!(change, ConversationChange::Replaced { messages, .. } if messages.len() == 1));
}

crate::each_way! {
    a_suggestion_in_herdr_is_read_while_someone_wants_it_and_nothing_is_sent
    a_suggestion_of_another_source_is_got_the_same_way
    a_conversation_without_suggestions_is_read_as_usual
}

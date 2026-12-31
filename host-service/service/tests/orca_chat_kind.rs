//! 對話清單回報是 Bot 的對話、Bot 群組成員的對話,還是一般聊天(raychiutw/purrdr.host#604)。

use serde_json::{Value, json};

use crate::orca_actions::{SESSION, app, pane_until};
use crate::support::TestClient;
use crate::support::fake_orca::FakeOrca;

const ROSE: &str = "00000000-0000-4000-8000-0000000000c1";
const FERN: &str = "00000000-0000-4000-8000-0000000000c2";

async fn kind_of(client: &mut TestClient, chat: &str, expected: Value) {
    pane_until(client, &format!("orca:{chat}"), |agent| {
        agent["conversation"].is_string() && agent["chat_kind"] == expected
    })
    .await;
}

#[tokio::test]
async fn each_chat_says_what_it_is() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", SESSION);
    orca.open_group("種子小組", &[("Fern", "bot-group-member-b")]);
    orca.change_group(|group| group["threads"] = json!([{ "id": "thread-1", "members": [{ "botId": "bot-Fern", "sessionId": "bot-group-thread" }] }]));
    orca.add_bot("Rose", ROSE);
    orca.open_folder_chat("chat-bot", "session-bot", ROSE);
    orca.open_folder_chat("chat-patrol", "session-patrol", ROSE);
    orca.open_folder_chat("chat-member", "bot-group-member-b", "group-home");
    orca.open_folder_chat("chat-thread", "bot-group-thread", "group-home");
    orca.open_folder_chat("chat-left", "bot-group-nobody", ROSE);
    orca.open_folder_chat("chat-project", "session-project", "a-project-folder");
    orca.open_terminal("tab-1:1", "terminal-a");
    orca.change_row("terminal-a", json!({ "worktreeId": format!("folder:{ROSE}") }));
    let (_service, mut client) = app(&orca).await;

    let cases = [
        ("chat-bot", json!("bot")),
        ("chat-patrol", json!("bot")),
        ("chat-member", json!("bot_group")),
        ("chat-thread", json!("bot_group")),
        // 群組裡已經沒有的成員判斷不出來,不當成 Bot。
        ("chat-left", Value::Null),
        ("chat-project", Value::Null),
        ("chat-a", Value::Null),
    ];
    for (chat, expected) in cases {
        kind_of(&mut client, chat, expected).await;
    }
    let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
    let terminal = list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["session"]["value"] == "terminal-a");
    assert_eq!(terminal.map(|agent| agent.get("chat_kind")), Some(None), "{list}");
}

#[tokio::test]
async fn bots_and_groups_that_come_and_go_are_followed() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", SESSION);
    let (_service, mut client) = app(&orca).await;

    orca.add_bot("Rose", ROSE);
    orca.open_folder_chat("chat-bot", "session-bot", ROSE);
    kind_of(&mut client, "chat-bot", json!("bot")).await;

    orca.remove_bot("Rose");
    orca.add_bot("Fern", FERN);
    orca.open_folder_chat("chat-fern", "session-fern", FERN);
    kind_of(&mut client, "chat-fern", json!("bot")).await;
    kind_of(&mut client, "chat-bot", Value::Null).await;

    orca.open_group("種子小組", &[("Fern", "bot-group-member-b")]);
    orca.open_folder_chat("chat-member", "bot-group-member-b", "group-home");
    kind_of(&mut client, "chat-member", json!("bot_group")).await;

    orca.change_group(|group| group["members"] = json!([]));
    orca.open_chat("chat-later", "session-later");
    kind_of(&mut client, "chat-member", Value::Null).await;
}

#[tokio::test]
async fn bots_are_asked_about_only_when_folder_chats_change() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", SESSION);
    let (_service, mut client) = app(&orca).await;
    assert_eq!(orca.requests("bots.list").len(), 0);

    orca.add_bot("Rose", ROSE);
    orca.open_folder_chat("chat-bot", "session-bot", ROSE);
    kind_of(&mut client, "chat-bot", json!("bot")).await;
    orca.open_chat("chat-later", "session-later");
    kind_of(&mut client, "chat-later", Value::Null).await;

    assert_eq!(orca.requests("bots.list").len(), 1);
}

#[tokio::test]
async fn an_orca_that_cannot_list_bots_still_lists_the_chats() {
    let orca = FakeOrca::start().await;
    orca.open_folder_chat("chat-a", SESSION, ROSE);
    orca.refuse_with("bots.list", "method_not_found");
    let (_service, mut client) = app(&orca).await;

    kind_of(&mut client, "chat-a", Value::Null).await;
}

//! 以 client 列出並讀取 herdr 以外來源的聊天。對面是行程內真的主機服務,herdr 是假的,來源是虛構的工具。

use crate::support;

use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_source::{SourceSession, Unavailable};
use purrdr_host_service::protocol::{AgentCapability, AgentStatus};
use purrdr_relay_client::{
    Ability, AgentMessage, AgentMessageDirection, ChatStatus, Connection, Conversation, ConversationChange, Error, HostOs, LastMessage, Message,
    OtherChatUpdates, OtherChats, Part, Role, SourceState,
};
use serde_json::{Value, json};
use support::memory_source::{MemorySource, session};
use support::relay_host::{RelayHost, Way, within};

use crate::relay_client_new_chat::{herdr_with, snapshot};

fn seeds() -> Arc<MemorySource> {
    MemorySource::new("seedling", "Seedling 2", vec![waiting("chat-1"), session("chat-2")])
}

fn waiting(key: &str) -> SourceSession {
    SourceSession {
        status: AgentStatus::Blocked,
        group_name: Some("園藝".to_owned()),
        capabilities: vec![AgentCapability::Read, AgentCapability::Send, AgentCapability::Answer],
        ..session(key)
    }
}

pub async fn host_with(sources: &[&Arc<MemorySource>]) -> RelayHost {
    let herdr = herdr_with(snapshot(&[("w1", &[("w1:t1", "w1:p1", Some("working"))])])).await;
    let sources: Vec<_> = sources.iter().map(|source| (*source).clone()).collect();
    let configure = move |config| HostServiceConfig {
        agent_sources: sources.iter().map(|source| source.clone() as _).collect(),
        ..config
    };
    RelayHost::start_with(herdr, configure).await
}

/// 主機要先收到來源的清單。
pub async fn updated(updates: &mut OtherChatUpdates, expected: impl Fn(&OtherChats) -> bool) -> OtherChats {
    within(async {
        loop {
            match updates.next().await.expect("還連著") {
                Ok(listed) if expected(&listed) => return listed,
                _ => {}
            }
        }
    })
    .await
}

fn status(listed: &OtherChats, id: &str) -> Option<ChatStatus> {
    listed.chats.iter().find(|chat| chat.name.as_deref() == Some(id)).map(|chat| chat.status)
}

async fn other_chats_are_listed_only_when_asked_for(way: Way) {
    let (seeds, more) = (seeds(), MemorySource::new("later-tool", "Later", vec![session("chat-1")]));
    let host = host_with(&[&seeds, &more]).await;
    let plain = host.connect(way).await;
    let including = host.connect_including_other_sources(way).await;

    let listed = updated(&mut including.watch_other_chats(), |listed| listed.chats.len() == 3).await;

    let sources: Vec<_> = listed
        .sources
        .iter()
        .map(|source| (source.id.as_str(), source.name.as_str(), source.state))
        .collect();
    assert_eq!(
        sources,
        [
            ("seedling", "Seedling 2", SourceState::Available),
            ("later-tool", "Later", SourceState::Available)
        ]
    );
    let chat = &listed.chats[0];
    assert_eq!(
        (chat.source.as_str(), chat.source_name.as_str(), chat.name.as_deref()),
        ("seedling", "Seedling 2", Some("對話 chat-1"))
    );
    assert_eq!((chat.agent.as_deref(), chat.status), (Some("Claude Code"), ChatStatus::NeedsYou));
    assert_eq!(chat.group.as_deref(), Some("園藝"));
    assert_eq!(chat.folder.as_deref(), Some("/Users/demo/Projects/seed-list"));
    assert!(chat.can(Ability::Send) && chat.can(Ability::Answer) && !chat.can(Ability::Stop));
    assert_eq!(listed.chats[2].source.as_str(), "later-tool");
    let ids: std::collections::HashSet<_> = listed.chats.iter().map(|chat| &chat.id).collect();
    assert_eq!(ids.len(), 3);

    assert_eq!(within(plain.other_chats()).await, Err(Error::HostTooOld));
    let chats = within(plain.chats()).await.unwrap();
    assert_eq!((chats.len(), &chats), (1, &within(including.chats()).await.unwrap()), "herdr 的不變");
    assert_eq!(
        within(plain.workspaces()).await.unwrap(),
        within(including.workspaces()).await.unwrap(),
        "herdr 的不變"
    );
}

async fn other_chats_are_read_again_when_asked(way: Way) {
    let seeds = seeds();
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    let refresher = updates.refresher();
    updated(&mut updates, |listed| listed.chats.len() == 2).await;

    assert_eq!(within(refresher.refresh()).await, Ok(()));

    let plain = host.connect(way).await;
    let refused = plain.watch_other_chats();
    assert_eq!(within(refused.refresher().refresh()).await, Err(Error::HostTooOld));
}

async fn chats_of_a_source_that_went_away_stay_and_come_back(way: Way) {
    let seeds = seeds();
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    updated(&mut updates, |listed| listed.chats.len() == 2).await;

    seeds.unavailable(Unavailable::NotRunning);
    let away = updated(&mut updates, |listed| listed.sources[0].state == SourceState::NotRunning).await;
    assert_eq!(away.chats.len(), 2);
    for chat in &away.chats {
        assert_eq!((chat.status, chat.abilities.len(), &chat.conversation), (ChatStatus::Unknown, 0, &None));
    }

    seeds.available(vec![session("chat-2")]);
    let back = updated(&mut updates, |listed| listed.sources[0].state == SourceState::Available).await;
    assert_eq!((back.chats.len(), status(&back, "對話 chat-2")), (1, Some(ChatStatus::Idle)));
}

async fn a_chat_that_needs_you_or_is_done_is_told(way: Way) {
    let seeds = seeds();
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    updated(&mut updates, |listed| status(listed, "對話 chat-2") == Some(ChatStatus::Idle)).await;

    for (now, expected) in [
        (AgentStatus::Working, ChatStatus::Working),
        (AgentStatus::Blocked, ChatStatus::NeedsYou),
        (AgentStatus::Done, ChatStatus::Done),
    ] {
        seeds.change(SourceSession {
            status: now,
            ..session("chat-2")
        });
        updated(&mut updates, |listed| status(listed, "對話 chat-2") == Some(expected)).await;
    }
}

async fn other_chats_are_listed_without_herdr(way: Way) {
    let seeds = seeds();
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    host.herdr.set_reply("session.snapshot", snapshot(&[]));
    assert_eq!(within(connection.chats()).await, Ok(Vec::new()), "herdr 上沒有聊天");

    host.herdr.drops("session.snapshot");

    assert_eq!(within(connection.chats()).await, Err(Error::HerdrFailed), "讀不到 herdr");
    updated(&mut connection.watch_other_chats(), |listed| listed.chats.len() == 2).await;
}

async fn next(conversation: &mut Conversation) -> ConversationChange {
    within(conversation.next()).await.unwrap().unwrap()
}

fn texts(messages: &[Message]) -> Vec<&str> {
    let texts = messages.iter().flat_map(|message| &message.parts);
    texts
        .map(|part| match part {
            Part::Text(text) => text.as_str(),
            other => panic!("只有文字:{other:?}"),
        })
        .collect()
}

async fn first_other_chat(connection: &Connection) -> purrdr_relay_client::OtherChat {
    updated(&mut connection.watch_other_chats(), |listed| !listed.chats.is_empty())
        .await
        .chats
        .remove(0)
}

async fn an_other_chat_is_read_like_one_in_herdr(way: Way) {
    let seeds = seeds();
    let words: Vec<String> = (0..201).map(|number| format!("第 {number} 句")).collect();
    for text in &words {
        seeds.say("conversation-chat-1", "user", text);
    }
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let chat = first_other_chat(&connection).await;
    assert!(chat.can(Ability::Read));

    let mut conversation = connection.conversation(&chat.conversation.unwrap());
    match next(&mut conversation).await {
        ConversationChange::Replaced { messages, has_older } => {
            assert_eq!((texts(&messages), has_older), (words[1..].iter().map(String::as_str).collect(), true))
        }
        other => panic!("{other:?}"),
    }
    seeds.say("conversation-chat-1", "assistant", "新的");
    match next(&mut conversation).await {
        ConversationChange::Newer(messages) => assert_eq!(texts(&messages), ["新的"]),
        other => panic!("{other:?}"),
    }
    conversation.load_older();
    match next(&mut conversation).await {
        ConversationChange::Older { messages, has_older } => assert_eq!((texts(&messages), has_older), (vec!["第 0 句"], false)),
        other => panic!("{other:?}"),
    }
}

async fn an_other_chat_that_cannot_be_read_offers_no_conversation(way: Way) {
    let unreadable = SourceSession {
        capabilities: vec![AgentCapability::Stop],
        ..session("chat-1")
    };
    let host = host_with(&[&MemorySource::new("seedling", "Seedling 2", vec![unreadable])]).await;
    let connection = host.connect_including_other_sources(way).await;

    let chat = first_other_chat(&connection).await;

    assert!(chat.can(Ability::Stop) && !chat.can(Ability::Read));
    assert_eq!(chat.conversation, None);
}

async fn a_conversation_from_before_reconnecting_is_opened_again_from_the_list(way: Way) {
    let seeds = seeds();
    seeds.say("conversation-chat-1", "user", "之前");
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    let before = updated(&mut updates, |listed| !listed.chats.is_empty()).await.chats.remove(0);
    let mut old = connection.conversation(before.conversation.as_ref().unwrap());
    next(&mut old).await;

    let _host = host.restart().await;

    let refused = within(async {
        loop {
            if let Err(error) = old.next().await.expect("還連著") {
                return error;
            }
        }
    })
    .await;
    assert_eq!(refused, Error::ConversationUnavailable);
    let after = updated(&mut updates, |listed| {
        listed
            .chats
            .iter()
            .any(|chat| chat.id == before.id && chat.conversation.is_some() && chat.conversation != before.conversation)
    })
    .await
    .chats
    .remove(0);
    let mut again = connection.conversation(after.conversation.as_ref().unwrap());
    match next(&mut again).await {
        ConversationChange::Replaced { messages, .. } => assert_eq!(texts(&messages), ["之前"]),
        other => panic!("{other:?}"),
    }
}

fn last_message<'a>(listed: &'a OtherChats, id: &str) -> Option<&'a LastMessage> {
    listed.chats.iter().find(|chat| chat.name.as_deref() == Some(id))?.last_message.as_ref()
}

fn last_text<'a>(listed: &'a OtherChats, id: &str) -> Option<&'a str> {
    last_message(listed, id).map(|message| message.text.as_str())
}

async fn an_other_chat_has_its_last_message_like_one_in_herdr(way: Way) {
    let seeds = seeds();
    seeds.say("conversation-chat-1", "user", "**整理**一下");
    seeds.say("conversation-chat-2", "assistant", "token: hunter2hunter2");
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();

    let listed = updated(&mut updates, |listed| {
        listed.chats.iter().filter(|chat| chat.last_message.is_some()).count() == 2
    })
    .await;
    let message = LastMessage {
        text: "整理一下".to_owned(),
        sent_at: Some("2026-12-23T01:00:01.000Z".to_owned()),
        from_user: true,
        may_contain_secret: Some(false),
    };
    assert_eq!(last_message(&listed, "對話 chat-1"), Some(&message));
    let secret = last_message(&listed, "對話 chat-2").unwrap();
    assert_eq!((secret.from_user, secret.may_contain_secret), (false, Some(true)));
    assert!(!format!("{listed:?}{}", host.log()).contains("hunter2"));

    seeds.say("conversation-chat-2", "assistant", "做完了");
    seeds.change(SourceSession {
        status: AgentStatus::Done,
        ..session("chat-2")
    });
    updated(&mut updates, |listed| last_text(listed, "對話 chat-2") == Some("做完了")).await;

    seeds.say("conversation-chat-1", "user", "再一次");
    assert_eq!(within(updates.refresher().refresh()).await, Ok(()));
    updated(&mut updates, |listed| last_text(listed, "對話 chat-1") == Some("再一次")).await;
}

async fn a_source_that_went_away_leaves_no_last_message_until_it_is_back(way: Way) {
    let seeds = seeds();
    seeds.say("conversation-chat-2", "user", "之前");
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let mut updates = connection.watch_other_chats();
    updated(&mut updates, |listed| last_text(listed, "對話 chat-2") == Some("之前")).await;

    seeds.unavailable(Unavailable::NotRunning);
    let away = updated(&mut updates, |listed| listed.sources[0].state == SourceState::NotRunning).await;
    assert!(away.chats.iter().all(|chat| chat.last_message.is_none()));

    seeds.say("conversation-chat-2", "user", "之後");
    seeds.available(vec![session("chat-2")]);
    let back = updated(&mut updates, |listed| last_message(listed, "對話 chat-2").is_some()).await;
    assert_eq!(last_text(&back, "對話 chat-2"), Some("之後"));
}

async fn the_operating_system_of_the_host_is_told(way: Way) {
    let host = host_with(&[]).await;
    let expected = match std::env::consts::OS {
        "macos" => HostOs::MacOs,
        "windows" => HostOs::Windows,
        _ => HostOs::Linux,
    };
    assert_eq!(host.connect(way).await.host_os(), Some(expected));
}

fn agent_messages(direction: &str, items: Value) -> Value {
    json!({"type": "agentMessages", "direction": direction, "items": items})
}

fn mail(name: Option<&str>, subject: Option<&str>, body: &str) -> AgentMessage {
    AgentMessage {
        name: name.map(str::to_owned),
        subject: subject.map(str::to_owned),
        body: body.to_owned(),
        purpose: None,
    }
}

/// 每則訊息的 id、角色與唯一的片段。
fn told(messages: Vec<Message>) -> Vec<(String, Role, Part)> {
    messages
        .into_iter()
        .map(|mut message| (message.id, message.role, message.parts.remove(0)))
        .collect()
}

/// 前 201 則,每三則是收到的兩封、寄出的一封與安靜的回覆。
fn correspond(seeds: &MemorySource) {
    for number in 0..67 {
        let received = json!([{"name": "審查工人", "subject": format!("#{number} 完成 🎉"), "body": "已併入 ✅。\n詳見 PR。"}, {"body": "第二封"}]);
        seeds.say_between_agents(
            "conversation-chat-1",
            "system",
            &agent_messages("received", received),
            Some("審查工人 寄來兩封"),
        );
        let sent = json!([{"name": "協調者", "body": "NO_REPLY"}]);
        seeds.say_between_agents("conversation-chat-1", "system", &agent_messages("sent", sent), Some("寄給協調者"));
        seeds.say_between_agents("conversation-chat-1", "assistant", &json!({"type": "quiet"}), None);
    }
}

fn corresponded(number: usize) -> (String, Role, Part) {
    let id = format!("m{}", number + 1);
    let received = vec![
        mail(Some("審查工人"), Some(&format!("#{} 完成 🎉", number / 3)), "已併入 ✅。\n詳見 PR。"),
        mail(None, None, "第二封"),
    ];
    match number % 3 {
        0 => (
            id,
            Role::System,
            Part::AgentMessages {
                direction: AgentMessageDirection::Received,
                messages: received,
            },
        ),
        1 => {
            let messages = vec![mail(Some("協調者"), None, "NO_REPLY")];
            (
                id,
                Role::System,
                Part::AgentMessages {
                    direction: AgentMessageDirection::Sent,
                    messages,
                },
            )
        }
        _ => (id, Role::Agent, Part::Quiet),
    }
}

async fn what_agents_tell_each_other_is_not_what_the_user_says(way: Way) {
    let seeds = seeds();
    correspond(&seeds);
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_reading_agent_messages(way).await;
    let mut updates = connection.watch_other_chats();
    let before = updated(&mut updates, |listed| !listed.chats.is_empty()).await.chats.remove(0);
    let mut conversation = connection.conversation(before.conversation.as_ref().unwrap());

    match next(&mut conversation).await {
        ConversationChange::Replaced { messages, has_older } => {
            assert_eq!((told(messages), has_older), ((1..201).map(corresponded).collect(), true));
        }
        other => panic!("{other:?}"),
    }
    let envelope = "──── From: someone (worker) ────";
    for said in ["NO_REPLY", envelope] {
        seeds.say("conversation-chat-1", "user", said);
        match next(&mut conversation).await {
            ConversationChange::Newer(messages) => assert_eq!((messages[0].role, texts(&messages)), (Role::User, vec![said]), "使用者自己打的"),
            other => panic!("{other:?}"),
        }
    }
    seeds.say("conversation-chat-1", "assistant", "NO_");
    match next(&mut conversation).await {
        ConversationChange::Newer(messages) => assert_eq!((messages[0].id.as_str(), texts(&messages)), ("m204", vec!["NO_"])),
        other => panic!("{other:?}"),
    }
    seeds.rewrite_newest("conversation-chat-1", "assistant", &json!({"type": "quiet"}));
    match next(&mut conversation).await {
        ConversationChange::Newer(messages) => assert_eq!(told(messages), [("m204".to_owned(), Role::Agent, Part::Quiet)]),
        other => panic!("{other:?}"),
    }
    conversation.load_older();
    match next(&mut conversation).await {
        ConversationChange::Older { messages, has_older } => assert_eq!((told(messages), has_older), (vec![corresponded(0)], false)),
        other => panic!("{other:?}"),
    }

    let _host = host.restart().await;
    let after = updated(&mut updates, |listed| {
        let again = listed.chats.iter().find(|chat| chat.id == before.id);
        again.is_some_and(|chat| chat.conversation.is_some() && chat.conversation != before.conversation)
    })
    .await
    .chats
    .remove(0);
    match next(&mut connection.conversation(after.conversation.as_ref().unwrap())).await {
        ConversationChange::Replaced { messages, .. } => {
            let told = told(messages);
            assert_eq!(told[..197], (4..201).map(corresponded).collect::<Vec<_>>(), "重新連線後仍分得出來");
            assert_eq!(told[199].2, Part::Quiet);
        }
        other => panic!("{other:?}"),
    }
}

async fn agent_messages_are_plain_notes_unless_asked_for(way: Way) {
    let seeds = seeds();
    let received = agent_messages("received", json!([{"name": "審查工人", "body": "好了"}]));
    seeds.say_between_agents("conversation-chat-1", "system", &received, Some("審查工人\n好了"));
    seeds.say_between_agents("conversation-chat-1", "assistant", &json!({"type": "quiet"}), None);
    let host = host_with(&[&seeds]).await;
    let connection = host.connect_including_other_sources(way).await;
    let chat = first_other_chat(&connection).await;

    match next(&mut connection.conversation(&chat.conversation.unwrap())).await {
        ConversationChange::Replaced { messages, .. } => {
            assert_eq!(told(messages), [("m1".to_owned(), Role::System, Part::Note("審查工人\n好了".to_owned()))]);
        }
        other => panic!("{other:?}"),
    }
}

crate::each_way! {
    an_other_chat_has_its_last_message_like_one_in_herdr
    a_source_that_went_away_leaves_no_last_message_until_it_is_back
    the_operating_system_of_the_host_is_told
    what_agents_tell_each_other_is_not_what_the_user_says
    agent_messages_are_plain_notes_unless_asked_for
    other_chats_are_listed_only_when_asked_for
    other_chats_are_read_again_when_asked
    chats_of_a_source_that_went_away_stay_and_come_back
    a_chat_that_needs_you_or_is_done_is_told
    other_chats_are_listed_without_herdr
    an_other_chat_is_read_like_one_in_herdr
    an_other_chat_that_cannot_be_read_offers_no_conversation
    a_conversation_from_before_reconnecting_is_opened_again_from_the_list
}

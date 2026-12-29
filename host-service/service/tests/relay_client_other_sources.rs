//! 以 client 列出並讀取 herdr 以外來源的聊天。對面是行程內真的主機服務,herdr 是假的,來源是虛構的工具。

use crate::support;

use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_source::{SourceSession, Unavailable};
use purrdr_host_service::protocol::{AgentCapability, AgentStatus};
use purrdr_relay_client::{Ability, ChatStatus, Connection, Conversation, ConversationChange, Error, Message, OtherChatUpdates, OtherChats, Part, SourceState};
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

crate::each_way! {
    other_chats_are_listed_only_when_asked_for
    other_chats_are_read_again_when_asked
    chats_of_a_source_that_went_away_stay_and_come_back
    a_chat_that_needs_you_or_is_done_is_told
    other_chats_are_listed_without_herdr
    an_other_chat_is_read_like_one_in_herdr
    an_other_chat_that_cannot_be_read_offers_no_conversation
    a_conversation_from_before_reconnecting_is_opened_again_from_the_list
}

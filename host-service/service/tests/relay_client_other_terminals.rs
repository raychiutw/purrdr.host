//! 以 client 使用 herdr 以外來源的終端機。對面是行程內真的主機服務,herdr 是假的,來源與它的終端機是虛構的。

use std::sync::Arc;
use std::time::Duration;

use purrdr_host_service::agent_source::{ActFailure, SourceSession};
use purrdr_host_service::protocol::AgentCapability;
use purrdr_relay_client::{
    Ability, Capability, Connection, Error, OtherChat, Scroll, ScrollDirection, ScrollSource, Terminal, TerminalEnd, TerminalEvent, TerminalOpening,
    TerminalSize,
};

use crate::relay_client_other_sources::{host_with, updated};
use crate::support::HANG_LIMIT;
use crate::support::memory_source::{MemorySource, session};
use crate::support::memory_terminal::DESKTOP;
use crate::support::relay_host::{RelayHost, Way, within};

const SIZE: TerminalSize = TerminalSize { columns: 40, rows: 12 };

fn chat(capabilities: &[AgentCapability]) -> SourceSession {
    SourceSession {
        capabilities: capabilities.to_vec(),
        ..session("chat-1")
    }
}

async fn tool_and_host() -> (Arc<MemorySource>, RelayHost) {
    let tool = MemorySource::new("seedling", "Seedling 2", vec![chat(&[AgentCapability::Terminal])]);
    let host = host_with(&[&tool]).await;
    (tool, host)
}

async fn listed(connection: &Connection, expected: impl Fn(&OtherChat) -> bool) -> OtherChat {
    let mut updates = connection.watch_other_chats();
    updated(&mut updates, |listed| listed.chats.first().is_some_and(&expected))
        .await
        .chats
        .remove(0)
}

async fn open(connection: &Connection, opening: TerminalOpening) -> Terminal {
    let chat = listed(connection, |chat| chat.can(Ability::Terminal)).await;
    within(connection.open_other_terminal(&chat, SIZE, opening)).await.unwrap()
}

/// 讀到畫面是 `size` 為止,一路上的內容接在一起。
async fn shown_at(terminal: &mut Terminal, size: (usize, usize)) -> String {
    let mut shown = String::new();
    within(async {
        loop {
            match terminal.next().await.expect("還開著") {
                TerminalEvent::Replay { size: now, bytes, .. } | TerminalEvent::Output { size: now, bytes } => {
                    shown.push_str(&String::from_utf8_lossy(&bytes));
                    if (usize::from(now.columns), usize::from(now.rows)) == size {
                        return;
                    }
                }
                TerminalEvent::Closed(end) => panic!("不該結束:{end:?}"),
            }
        }
    })
    .await;
    shown
}

async fn until(what: &str, is_done: impl Fn() -> bool) {
    within(async {
        while !is_done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(is_done(), "{what}");
}

async fn end(terminal: &mut Terminal) -> TerminalEnd {
    within(async {
        loop {
            if let TerminalEvent::Closed(end) = terminal.next().await.expect("結束前要有原因") {
                return end;
            }
        }
    })
    .await
}

async fn the_terminal_of_an_other_chat_is_used_and_let_go(way: Way) {
    let (tool, host) = tool_and_host().await;
    for line in 1..=60 {
        tool.terminal.print(&format!("line {line} of the log\r\n"));
    }
    let connection = host.connect_including_other_sources(way).await;
    assert!(connection.supports(Capability::OtherTerminalSizes));
    let mut terminal = open(&connection, TerminalOpening::User).await;

    let first = within(terminal.next()).await.unwrap();
    let TerminalEvent::Replay { bytes, full_screen: false, .. } = first else {
        panic!("先補上捲出畫面的:{first:?}")
    };
    assert!(String::from_utf8_lossy(&bytes).contains("line 1 of the log"));
    shown_at(&mut terminal, (40, 12)).await;
    assert!(terminal.is_sized_here() && !terminal.is_read_only());
    terminal.input("好\r".as_bytes()).unwrap();
    until("打進去", || tool.terminal.typed() == "好\r").await;

    tool.terminal.print("\x1b[?1000h\x1b[?1006h");
    let up = Scroll {
        direction: ScrollDirection::Up,
        lines: 1,
        column: 3,
        row: 4,
        source: ScrollSource::Wheel,
    };
    until("程式收到捲動", || {
        terminal.scroll(up).unwrap();
        tool.terminal.typed().contains("\x1b[<64;4;5M")
    })
    .await;

    terminal.resize(TerminalSize { columns: 60, rows: 20 }).unwrap();
    shown_at(&mut terminal, (60, 20)).await;
    assert!(terminal.is_sized_here());

    drop(terminal);
    until("離開後還原", || tool.terminal.size() == DESKTOP).await;
    let mut terminal = open(&connection, TerminalOpening::User).await;
    shown_at(&mut terminal, (40, 12)).await;
    host.drop_client().await;
    if way != Way::Relay {
        assert_eq!(end(&mut terminal).await, TerminalEnd::Interrupted, "沒有接回");
        until("斷線後還原", || tool.terminal.size() == DESKTOP).await;
    }
}

async fn the_computer_keeps_the_size_it_took_back_until_the_user_asks(way: Way) {
    let (tool, host) = tool_and_host().await;
    let connection = host.connect_including_other_sources(way).await;
    let mut terminal = open(&connection, TerminalOpening::User).await;
    shown_at(&mut terminal, (40, 12)).await;

    tool.terminal.take_back();
    shown_at(&mut terminal, DESKTOP).await;
    assert!(!terminal.is_sized_here());
    drop(terminal);

    let mut terminal = open(&connection, TerminalOpening::Automatic).await;
    shown_at(&mut terminal, DESKTOP).await;
    assert!(!terminal.is_sized_here());
    drop(terminal);

    let mut terminal = open(&connection, TerminalOpening::User).await;
    shown_at(&mut terminal, (40, 12)).await;
    assert!(terminal.is_sized_here());
}

async fn a_read_only_device_only_looks(way: Way) {
    let (tool, host) = tool_and_host().await;
    tool.terminal.print("hello");
    let connection = host.connect_read_only_including_other_sources(way).await;
    let mut terminal = open(&connection, TerminalOpening::User).await;

    assert!(shown_at(&mut terminal, DESKTOP).await.contains("hello"));
    assert!(terminal.is_read_only() && !terminal.is_sized_here());
    assert_eq!(terminal.input(b"ls\r"), Err(Error::ReadOnly));
    assert_eq!(terminal.resize(SIZE), Err(Error::ReadOnly));
    assert_eq!((tool.terminal.typed().as_str(), tool.terminal.size()), ("", DESKTOP));
}

async fn a_terminal_that_ended_or_cannot_be_opened_says_so_at_once(way: Way) {
    let (tool, host) = tool_and_host().await;
    let connection = host.connect_including_other_sources(way).await;
    let mut terminal = open(&connection, TerminalOpening::User).await;
    shown_at(&mut terminal, (40, 12)).await;
    let before = listed(&connection, |chat| chat.can(Ability::Terminal)).await;

    let plain = host.connect(way).await;
    assert_eq!(opened(&plain, &before).await, Err(Error::HostTooOld));

    tool.terminal.exit();
    assert_eq!(end(&mut terminal).await, TerminalEnd::Exited);
    let refused = async {
        while terminal.input(b"x").is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        terminal.input(b"x")
    };
    assert_eq!(within(refused).await, Err(Error::TerminalClosed));
    tool.terminal.refuse(ActFailure::Changed);
    let mut gone = open(&connection, TerminalOpening::User).await;
    let ended = tokio::time::timeout(HANG_LIMIT, end(&mut gone)).await;
    assert_eq!(ended, Ok(TerminalEnd::NotFound));

    tool.change(chat(&[AgentCapability::Read]));
    let after = listed(&connection, |chat| !chat.can(Ability::Terminal)).await;
    assert_eq!(opened(&connection, &after).await, Err(Error::ActionUnsupported), "列表就看得出來");
    assert_eq!(opened(&connection, &before).await, Err(Error::ActionUnsupported));
    tool.remove("chat-1");
    let mut updates = connection.watch_other_chats();
    updated(&mut updates, |listed| listed.chats.is_empty()).await;
    assert_eq!(opened(&connection, &before).await, Err(Error::ChatChanged));
}

async fn opened(connection: &Connection, chat: &OtherChat) -> Result<(), Error> {
    within(connection.open_other_terminal(chat, SIZE, TerminalOpening::User)).await.map(drop)
}

crate::each_way! {
    the_terminal_of_an_other_chat_is_used_and_let_go
    the_computer_keeps_the_size_it_took_back_until_the_user_asks
    a_read_only_device_only_looks
    a_terminal_that_ended_or_cannot_be_opened_says_so_at_once
}

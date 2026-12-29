//! 以 client 使用主機的登入 Shell。對面是行程內真的主機服務,以真的 PTY 執行乾淨環境的 `/bin/sh`。
#![cfg(unix)]

use std::path::Path;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::login_shell::{LoginShellOptions, ShellProgram};
use purrdr_relay_client::{Connection, Error, Terminal, TerminalEnd, TerminalEvent, TerminalSize};
use tempfile::TempDir;

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};

const SIZE: TerminalSize = TerminalSize { columns: 80, rows: 24 };

async fn host(home: &Path) -> RelayHost {
    let program = ShellProgram {
        program: "/bin/sh".into(),
        arguments: Vec::new(),
        environment: Some(vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("TERM".into(), "xterm".into()),
            ("PS1".into(), "$ ".into()),
            ("HOME".into(), home.to_string_lossy().into_owned()),
        ]),
        directory: Some(home.to_owned()),
    };
    let configure = move |config| HostServiceConfig {
        login_shell: LoginShellOptions {
            program: Some(program.clone()),
            ..LoginShellOptions::default()
        },
        ..config
    };
    RelayHost::start_with(herdr_with(&[]).await, configure).await
}

/// 收輸出直到出現 `expected`。
async fn shows(terminal: &mut Terminal, expected: &str) -> TerminalSize {
    let mut seen = String::new();
    loop {
        match within(terminal.next()).await {
            Some(TerminalEvent::Output { size, bytes } | TerminalEvent::Replay { size, bytes, .. }) => {
                seen.push_str(&String::from_utf8_lossy(&bytes));
                if seen.contains(expected) {
                    return size;
                }
            }
            other => panic!("還沒看到 {expected}:{other:?},已經有 {seen}"),
        }
    }
}

async fn ends(terminal: &mut Terminal) -> TerminalEnd {
    loop {
        match within(terminal.next()).await {
            Some(TerminalEvent::Closed(end)) => {
                assert_eq!(within(terminal.next()).await, None);
                return end;
            }
            Some(_) => {}
            None => panic!("沒有說明原因"),
        }
    }
}

async fn is_left(connection: &Connection) {
    within(async {
        while within(connection.shells()).await.unwrap().iter().any(|shell| shell.is_attached) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
}

/// 經中繼時每一項都拒絕,主機上沒有開任何 Shell。
async fn refused_through_the_relay(way: Way, host: &RelayHost) -> bool {
    if way != Way::Relay {
        return false;
    }
    let connection = host.connect(way).await;
    let id = "x".to_owned().into();
    assert_eq!(within(connection.open_shell(SIZE)).await.unwrap_err(), Error::NotThroughRelay);
    assert_eq!(within(connection.attach_shell(&id, SIZE)).await.unwrap_err(), Error::NotThroughRelay);
    assert_eq!(within(connection.shells()).await, Err(Error::NotThroughRelay));
    assert_eq!(within(connection.close_shell(&id)).await, Err(Error::NotThroughRelay));
    assert!(!host.service.audit_log().contains("\"shell\""), "{}", host.service.audit_log());
    true
}

async fn a_shell_goes_on_after_leaving_and_can_be_attached_again(way: Way) {
    let home = TempDir::new().unwrap();
    let host = host(home.path()).await;
    if refused_through_the_relay(way, &host).await {
        return;
    }
    let connection = host.connect(way).await;

    let mut opened = within(connection.open_shell(SIZE)).await.unwrap();
    opened.terminal.input(b"echo one$((1+1))\n").unwrap();
    assert_eq!(shows(&mut opened.terminal, "one2").await, SIZE);
    let wide = TerminalSize { columns: 100, rows: 30 };
    opened.terminal.resize(wide).unwrap();
    opened.terminal.input(b"stty size\n").unwrap();
    assert_eq!(shows(&mut opened.terminal, "30 100").await, wide);
    let shells = within(connection.shells()).await.unwrap();
    assert_eq!(
        (shells.len(), &shells[0].id, shells[0].is_attached, shells[0].size),
        (1, &opened.id, true, Some(wide))
    );

    drop(opened.terminal);
    is_left(&connection).await;
    let mut again = within(connection.attach_shell(&opened.id, SIZE)).await.unwrap();
    let Some(TerminalEvent::Replay { size, bytes, full_screen }) = within(again.next()).await else {
        panic!("先補上之前的畫面")
    };
    assert_eq!((size, full_screen), (SIZE, false));
    assert!(String::from_utf8_lossy(&bytes).contains("one2"));
    again.input(b"echo two$((1+1))\n").unwrap();
    shows(&mut again, "two2").await;

    let mut elsewhere = within(connection.attach_shell(&opened.id, SIZE)).await.unwrap();
    assert_eq!(ends(&mut again).await, TerminalEnd::Interrupted, "同一條連線只接一次");
    drop(again);
    elsewhere.input(b"echo three$((1+1))\n").unwrap();
    shows(&mut elsewhere, "three2").await;

    host.drop_client().await;
    assert_eq!(ends(&mut elsewhere).await, TerminalEnd::Interrupted);
    let mut back = within(connection.attach_shell(&opened.id, SIZE)).await.unwrap();
    shows(&mut back, "three2").await;
    back.input(b"exit\n").unwrap();
    assert_eq!(ends(&mut back).await, TerminalEnd::Exited);
    within(async {
        while back.input(b"x") != Err(Error::TerminalClosed) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(within(connection.attach_shell(&opened.id, SIZE)).await.unwrap_err(), Error::ShellGone);
    assert_eq!(within(connection.shells()).await, Ok(vec![]));
}

async fn a_shell_is_ended_on_purpose_and_only_a_few_can_be_open(way: Way) {
    let home = TempDir::new().unwrap();
    let host = host(home.path()).await;
    if refused_through_the_relay(way, &host).await {
        return;
    }
    let connection = host.connect(way).await;

    let mut first = within(connection.open_shell(SIZE)).await.unwrap();
    let second = within(connection.open_shell(SIZE)).await.unwrap();
    let _third = within(connection.open_shell(SIZE)).await.unwrap();
    assert_eq!(within(connection.open_shell(SIZE)).await.unwrap_err(), Error::ShellLimit);

    within(connection.close_shell(&first.id)).await.unwrap();
    assert_eq!(ends(&mut first.terminal).await, TerminalEnd::Ended);
    drop(second.terminal);
    within(connection.close_shell(&second.id)).await.unwrap();
    assert_eq!(within(connection.close_shell(&second.id)).await, Ok(()), "已經結束的也算");
    assert_eq!(within(connection.shells()).await.unwrap().len(), 1);

    let watcher = host.connect_read_only(way).await;
    assert_eq!(within(watcher.open_shell(SIZE)).await.unwrap_err(), Error::ReadOnly);
    assert_eq!(within(watcher.close_shell(&first.id)).await, Err(Error::ReadOnly));
    assert_eq!(within(watcher.shells()).await, Ok(vec![]), "別台裝置開的看不到");
}

crate::each_way! {
    a_shell_goes_on_after_leaving_and_can_be_attached_again
    a_shell_is_ended_on_purpose_and_only_a_few_can_be_open
}

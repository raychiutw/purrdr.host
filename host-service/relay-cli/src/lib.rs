//! 命令列小工具的流程:讀一行配對連結,依序印出階段,核准後連線並列出聊天。憑證只在記憶體;不印連結、金鑰與權杖。

pub mod terminal;

use std::io::{self, BufRead, Write};

use purrdr_relay_client::{Cancelled, Chat, ChatStatus, Client, Connection, Credentials, Error, Stage};
use tokio::sync::mpsc;

/// 主機端看到的裝置名稱。
pub const DEVICE_NAME: &str = "Purrdr command-line client";

/// 讀一行;空的輸入回空字串,由配對流程判定格式不對。
pub fn read_link(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line)
}

/// 使用者對進行中的流程能做的事。
pub struct Controls {
    /// 每收到一次就是要求停止一次;第一次收拾好再結束,第二次立刻結束。
    pub stop: mpsc::Receiver<()>,
    /// 列出聊天之後再列一次;通道關閉就是結束。沒有就列一次便結束。
    pub list_again: Option<mpsc::Receiver<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// 列出了聊天,而且主機上沒有留下這台裝置。
    Succeeded,
    Failed,
    /// 使用者中途停止。
    Stopped,
}

const LISTED_ON_HOST: &str = "To remove it by hand, run `purrdr devices` and then `purrdr revoke <device id>` on the host.";

enum Paired {
    Approved(Credentials),
    /// 使用者停止了;停止的同時主機可能已經核准。
    Cancelled(Option<Credentials>),
    Failed,
}

/// 以連結配對、連線並列出聊天,把每個階段與結果寫到 `output`。不論怎麼結束都從主機移除這台裝置;移除不了是失敗。
pub async fn pair_and_list_chats(client: &Client, link: &str, output: &mut impl Write, controls: Controls) -> Outcome {
    let Controls { mut stop, mut list_again } = controls;
    let mut connection = None;
    let (credentials, outcome) = match pair(client, link, output, &mut stop).await {
        Paired::Failed => return Outcome::Failed,
        Paired::Cancelled(None) => return Outcome::Stopped,
        Paired::Cancelled(Some(credentials)) => (credentials, Outcome::Stopped),
        Paired::Approved(credentials) => {
            let outcome = tokio::select! {
                biased;
                () = stopped(&mut stop) => Outcome::Stopped,
                shown = show_chats(client, &credentials, &mut connection, output, list_again.as_mut()) => match shown {
                    Ok(true) => Outcome::Succeeded,
                    Ok(false) | Err(_) => Outcome::Failed,
                },
            };
            (credentials, outcome)
        }
    };
    let _ = say(output, "Removing this device from the host... (Ctrl-C leaves at once)");
    let removing = async {
        match connection {
            Some(connection) => connection.revoke().await,
            None => client.revoke(&credentials).await,
        }
    };
    let removed = tokio::select! {
        biased;
        () = stopped(&mut stop) => None,
        removed = removing => Some(removed),
    };
    let (message, outcome) = match removed {
        Some(Ok(())) => ("This device was removed from the host.".to_owned(), outcome),
        Some(Err(error)) => (
            format!("{error}\nThis device could not be removed; the host may still list it as \"{DEVICE_NAME}\". {LISTED_ON_HOST}"),
            Outcome::Failed,
        ),
        None => (
            format!("Left before the removal was confirmed; the host may still list this device as \"{DEVICE_NAME}\". {LISTED_ON_HOST}"),
            Outcome::Stopped,
        ),
    };
    let _ = say(output, &message);
    outcome
}

/// 等到使用者要求停止;沒有人能再要求時一直等。
async fn stopped(stop: &mut mpsc::Receiver<()>) {
    if stop.recv().await.is_none() {
        std::future::pending().await
    }
}

fn say(output: &mut impl Write, message: &str) -> io::Result<()> {
    writeln!(output, "{message}")?;
    output.flush()
}

/// 列出聊天;第一次就列不出來回 false。能重列時,之後的失敗只說明,由使用者決定再試或停止。
async fn show_chats(
    client: &Client,
    credentials: &Credentials,
    connection: &mut Option<Connection>,
    output: &mut impl Write,
    mut list_again: Option<&mut mpsc::Receiver<()>>,
) -> io::Result<bool> {
    let connection = match client.connect(credentials).await {
        Ok(connected) => connection.insert(connected),
        Err(error) => return say(output, &error.to_string()).map(|()| false),
    };
    match connection.chats().await {
        Ok(chats) => write_chats(&chats, output)?,
        Err(error) => return say(output, &error.to_string()).map(|()| false),
    }
    while let Some(list_again) = &mut list_again {
        say(output, "Press Enter to list the chats again, or Ctrl-C to finish.")?;
        if list_again.recv().await.is_none() {
            break;
        }
        match connection.chats().await {
            Ok(chats) => write_chats(&chats, output)?,
            Err(error) => say(output, &error.to_string())?,
        }
    }
    Ok(true)
}

fn write_chats(chats: &[Chat], output: &mut impl Write) -> io::Result<()> {
    if chats.is_empty() {
        return writeln!(
            output,
            "There are no chats on this host yet. Start an Agent in herdr on the host, then run this tool again."
        );
    }
    writeln!(output, "Chats on this host:")?;
    for chat in chats {
        let status = match chat.status {
            ChatStatus::NeedsYou => "Needs You",
            ChatStatus::Working => "Working",
            ChatStatus::Done => "Done",
            ChatStatus::Idle => "Idle",
            ChatStatus::Unknown => "Unknown",
        };
        write!(output, "  {status:<9}  {}", chat.name)?;
        if !chat.workspace.is_empty() && chat.workspace != chat.name {
            write!(output, " ({})", chat.workspace)?;
        }
        writeln!(output)?;
    }
    Ok(())
}

async fn pair(client: &Client, link: &str, output: &mut impl Write, stop: &mut mpsc::Receiver<()>) -> Paired {
    let mut pairing = match client.pair_over_relay(link, DEVICE_NAME) {
        Ok(pairing) => pairing,
        Err(error) => {
            let _ = say(output, &error.to_string());
            return Paired::Failed;
        }
    };
    let uncertain = format!("If it was approved at that very moment, the host may still list it as \"{DEVICE_NAME}\". {LISTED_ON_HOST}");
    let mut waiting = false;
    loop {
        let stage = tokio::select! {
            biased;
            () = stopped(stop) => {
                let _ = say(output, "Stopping... (Ctrl-C again leaves at once)");
                let cancelled = tokio::select! {
                    biased;
                    () = stopped(stop) => Cancelled::MayRemain,
                    cancelled = pairing.cancel() => cancelled,
                };
                return Paired::Cancelled(match cancelled {
                    Cancelled::Approved(credentials) => Some(credentials),
                    Cancelled::Withdrawn => {
                        if waiting {
                            let _ = say(output, "The pairing request was withdrawn.");
                        }
                        None
                    }
                    Cancelled::MayRemain => {
                        if waiting {
                            let _ = say(output, &format!("The pairing request was cancelled. {uncertain}"));
                        }
                        None
                    }
                });
            }
            stage = pairing.next() => stage.unwrap_or(Err(Error::ConnectionFailed)),
        };
        let shown = match stage {
            Ok(Stage::Connecting) => say(output, "Connecting to the host through the relay..."),
            Ok(Stage::WaitingForApproval { verification_code }) => {
                waiting = true;
                say(
                    output,
                    &format!("Waiting for approval. Enter this code on an approved device or on the host: {verification_code}"),
                )
            }
            Ok(Stage::Approved(credentials)) => {
                let _ = say(output, "Approved. This device is removed from the host again when this tool ends.");
                return Paired::Approved(credentials);
            }
            Ok(_) => Ok(()),
            Err(error) => {
                let _ = say(output, &error.to_string());
                if waiting && !matches!(error, Error::Denied | Error::LinkExpired) {
                    let _ = say(output, &uncertain);
                }
                return Paired::Failed;
            }
        };
        if shown.is_err() {
            return Paired::Failed;
        }
    }
}

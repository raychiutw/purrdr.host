//! 命令列小工具的流程:讀一行配對連結,依序印出階段,核准後連線並列出聊天。憑證只在記憶體;不印連結、金鑰與權杖。

pub mod terminal;

use std::io::{self, BufRead, Write};

use purrdr_relay_client::{Chat, ChatStatus, Client, Credentials, Error, Stage};

/// 主機端看到的裝置名稱。
pub const DEVICE_NAME: &str = "Purrdr command-line client";

/// 讀一行;空的輸入回空字串,由配對流程判定格式不對。
pub fn read_link(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line)
}

/// 以連結配對、連線並列出聊天,把每個階段與結果寫到 `output`;成功(包括沒有聊天)回 `true`。
pub async fn pair_and_list_chats(client: &Client, link: &str, output: &mut impl Write) -> io::Result<bool> {
    match run(client, link, output).await? {
        Ok(chats) => {
            write_chats(&chats, output)?;
            Ok(true)
        }
        Err(error) => {
            writeln!(output, "{error}")?;
            Ok(false)
        }
    }
}

async fn run(client: &Client, link: &str, output: &mut impl Write) -> io::Result<Result<Vec<Chat>, Error>> {
    let credentials = match pair(client, link, output).await? {
        Ok(credentials) => credentials,
        Err(error) => return Ok(Err(error)),
    };
    let connection = match client.connect(&credentials).await {
        Ok(connection) => connection,
        Err(error) => return Ok(Err(error)),
    };
    Ok(connection.chats().await)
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

async fn pair(client: &Client, link: &str, output: &mut impl Write) -> io::Result<Result<Credentials, Error>> {
    let mut pairing = match client.pair(link, DEVICE_NAME) {
        Ok(pairing) => pairing,
        Err(error) => return Ok(Err(error)),
    };
    while let Some(stage) = pairing.next().await {
        match stage {
            Ok(Stage::Connecting) => writeln!(output, "Connecting to the host through the relay...")?,
            Ok(Stage::WaitingForApproval { verification_code }) => writeln!(
                output,
                "Waiting for approval. Enter this code on an approved device or on the host: {verification_code}"
            )?,
            Ok(Stage::Approved(credentials)) => {
                writeln!(
                    output,
                    "Approved. Its credentials are not saved here, but the host now lists this device as \"{DEVICE_NAME}\"; to remove it, run `purrdr devices` and then `purrdr revoke <device id>` on the host."
                )?;
                output.flush()?;
                return Ok(Ok(credentials));
            }
            Ok(_) => {}
            Err(error) => return Ok(Err(error)),
        }
        output.flush()?;
    }
    Ok(Err(Error::ConnectionFailed))
}

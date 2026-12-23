//! 命令列小工具的流程:讀一行配對連結,依序印出階段與結果。不印連結、金鑰與權杖。

pub mod terminal;

use std::io::{self, BufRead, Write};

use purrdr_relay_client::{Client, Error, Stage};

/// 主機端看到的裝置名稱。
pub const DEVICE_NAME: &str = "Purrdr command-line client";

/// 讀一行;空的輸入回空字串,由配對流程判定格式不對。
pub fn read_link(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line)
}

/// 以連結配對,把每個階段與結果寫到 `output`;成功回 `true`。
pub async fn pair(client: &Client, link: &str, output: &mut impl Write) -> io::Result<bool> {
    match run(client, link, output).await? {
        Ok(()) => Ok(true),
        Err(error) => {
            writeln!(output, "{error}")?;
            Ok(false)
        }
    }
}

async fn run(client: &Client, link: &str, output: &mut impl Write) -> io::Result<Result<(), Error>> {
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
            Ok(Stage::Approved(_)) => {
                writeln!(
                    output,
                    "Approved. Its credentials are not saved here, but the host now lists this device as \"{DEVICE_NAME}\"; to remove it, run `purrdr devices` and then `purrdr revoke <device id>` on the host."
                )?;
                return Ok(Ok(()));
            }
            Ok(_) => {}
            Err(error) => return Ok(Err(error)),
        }
        output.flush()?;
    }
    Ok(Err(Error::ConnectionFailed))
}

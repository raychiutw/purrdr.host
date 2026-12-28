//! 以主機服務自己的指令加入與連線:`ssh-pair` 從標準輸入收請求、換出裝置權杖,`bridge` 在標準輸入輸出上轉送主機服務的連線。
//! 指令怎麼跑到主機上由呼叫端決定;權杖與裝置名稱只經標準輸入,不進參數。

use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use purrdr_protocol::{ErrorMessage, PairResponse};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::oneshot;
use tokio::time::timeout;
use yawc::{Frame, HttpRequestBuilder, Options, WebSocket};

use crate::connector::{DIAL_TIMEOUT, Wire, carry};
use crate::error::Error;

/// `bridge` 找不到執行中的主機服務。
const NOT_RUNNING: i32 = 3;
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// 輸入結束之後等程式自己結束的上限;超過就停掉它。
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const ANSWER_LIMIT: u64 = 64 << 10;
/// 主機服務的上限。
const FRAME_LIMIT: usize = 16 << 20;
const MESSAGE_LIMIT: usize = 64 << 20;

struct Running {
    program: Child,
    input: ChildStdin,
    output: ChildStdout,
}

/// 放掉 `Child` 就停掉程式。
fn run(mut command: Command) -> Result<Running, Error> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut program = command.spawn().map_err(|error| match error.kind() {
        ErrorKind::NotFound => Error::HostNotInstalled,
        _ => Error::ConnectionFailed,
    })?;
    match (program.stdin.take(), program.stdout.take()) {
        (Some(input), Some(output)) => Ok(Running { program, input, output }),
        _ => Err(Error::ConnectionFailed),
    }
}

/// 輸入輸出都放掉之後,程式為什麼連不上。
async fn reason(mut program: Child) -> Error {
    match timeout(EXIT_TIMEOUT, program.wait()).await {
        Ok(Ok(status)) if status.code() == Some(NOT_RUNNING) => Error::HostNotRunning,
        _ => Error::ConnectionFailed,
    }
}

/// 主機服務有沒有在執行。`bridge` 是轉送用的指令;不帶權杖,也不碰需要權杖的路徑。
pub(crate) async fn check(bridge: Command) -> Result<(), Error> {
    let Running {
        program,
        mut input,
        mut output,
    } = run(bridge)?;
    let asking = async {
        input.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await?;
        input.flush().await?;
        let mut start = [0; 5];
        output.read_exact(&mut start).await?;
        std::io::Result::Ok(&start == b"HTTP/")
    };
    let answered = matches!(timeout(DIAL_TIMEOUT, asking).await, Ok(Ok(true)));
    drop((input, output));
    let reason = reason(program).await;
    if answered { Ok(()) } else { Err(reason) }
}

/// 換一個裝置權杖。`ssh_pair` 是加入用的指令。
pub(crate) async fn join(ssh_pair: Command, device_name: &str) -> Result<String, Error> {
    let Running {
        program: _program,
        mut input,
        output,
    } = run(ssh_pair)?;
    let request = json!({"device_name": device_name, "read_only": false}).to_string();
    let asking = async {
        input.write_all(request.as_bytes()).await?;
        input.shutdown().await?;
        drop(input);
        let mut answer = String::new();
        output.take(ANSWER_LIMIT).read_to_string(&mut answer).await?;
        std::io::Result::Ok(answer)
    };
    let Ok(Ok(answer)) = timeout(JOIN_TIMEOUT, asking).await else {
        return Err(Error::ConnectionFailed);
    };
    if let Ok(paired) = serde_json::from_str::<PairResponse>(&answer) {
        return Ok(paired.device_token);
    }
    Err(serde_json::from_str::<ErrorMessage>(&answer).map_or(Error::ConnectionFailed, |error| Error::of_host(&error)))
}

/// 連上主機服務。`bridge` 是轉送用的指令。
pub(crate) async fn open(bridge: Command, device_token: &str) -> Result<Wire<String>, Error> {
    let Running { mut program, input, output } = run(bridge)?;
    let url = "ws://127.0.0.1/v1/ws".parse().map_err(|_| Error::ConnectionFailed)?;
    let request = HttpRequestBuilder::new().header("Authorization", format!("Bearer {device_token}"));
    let options = Options::default().with_limits(FRAME_LIMIT, MESSAGE_LIMIT);
    let greeting = WebSocket::handshake_with_request(url, tokio::io::join(output, input), options, request);
    let Ok(Ok(socket)) = timeout(DIAL_TIMEOUT, greeting).await else {
        return Err(reason(program).await);
    };
    let (held, released) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = released.await;
        let _ = timeout(EXIT_TIMEOUT, program.wait()).await;
    });
    Ok(carry(socket, Frame::text, held))
}

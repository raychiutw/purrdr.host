//! 以主機服務自己的指令加入與連線:`ssh-pair` 從標準輸入收請求、換出裝置權杖,`bridge` 在標準輸入輸出上轉送主機服務的連線。
//! 指令怎麼跑到主機上由呼叫端決定;權杖與裝置名稱只經標準輸入,不進參數。

use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use purrdr_protocol::{ErrorMessage, PairResponse};
use purrdr_relay_wire::direct;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::oneshot;
use tokio::time::timeout;
use yawc::{Frame, HttpRequestBuilder, Options, WebSocket};

use crate::connector::{DIAL_TIMEOUT, Wire, carry};
use crate::error::Error;
use crate::greeting::AfterGreeting;
use crate::ssh_command::Attempt;

const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// 輸入結束之後等程式自己結束的上限;超過就停掉它。
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const ANSWER_LIMIT: u64 = 64 << 10;

/// 要執行的指令,以及等它回答的上限。
pub(crate) struct Launch {
    command: Command,
    patience: Duration,
    /// 經 `ssh` 執行時,那一次的紀錄。
    attempt: Option<Attempt>,
}

impl Launch {
    pub(crate) fn over_ssh(command: Command, patience: Duration, attempt: Attempt) -> Self {
        Launch {
            command,
            patience,
            attempt: Some(attempt),
        }
    }

    pub(crate) fn waiting(self, patience: Duration) -> Self {
        Launch { patience, ..self }
    }
}

impl From<Command> for Launch {
    fn from(command: Command) -> Self {
        Launch {
            command,
            patience: DIAL_TIMEOUT,
            attempt: None,
        }
    }
}

struct Program {
    child: Child,
    attempt: Option<Attempt>,
}

impl Drop for Program {
    /// `ssh` 還在就連同它執行的跳板機連線一起停掉;它自己結束時會處理。
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.attempt.is_some()
            && let Some(group) = self.child.id().and_then(|id| i32::try_from(id).ok()).and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

struct Running {
    program: Program,
    input: ChildStdin,
    output: ChildStdout,
}

/// 放掉 `Child` 就停掉程式。
fn run(command: Command, attempt: Option<Attempt>) -> Result<Running, Error> {
    let mut command = command;
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(|error| match error.kind() {
        ErrorKind::NotFound if attempt.is_some() => Error::SshNotInstalled,
        ErrorKind::NotFound => Error::HostNotInstalled,
        _ => Error::ConnectionFailed,
    })?;
    match (child.stdin.take(), child.stdout.take()) {
        (Some(input), Some(output)) => Ok(Running {
            program: Program { child, attempt },
            input,
            output,
        }),
        _ => Err(Error::ConnectionFailed),
    }
}

/// 輸入輸出都放掉之後,程式為什麼連不上。
async fn reason(mut program: Program) -> Error {
    match (timeout(EXIT_TIMEOUT, program.child.wait()).await, &program.attempt) {
        (Ok(Ok(status)), Some(attempt)) => attempt.explain(status.code()),
        (Ok(Ok(status)), None) if status.code() == Some(i32::from(direct::BRIDGE_NOT_RUNNING)) => Error::HostNotRunning,
        _ => Error::ConnectionFailed,
    }
}

/// 執行完的 `ssh`。
pub(crate) struct Finished {
    pub(crate) code: Option<i32>,
    pub(crate) output: String,
    pub(crate) attempt: Attempt,
}

/// 不給輸入,等 `ssh` 執行完。
pub(crate) async fn finish(launch: Launch) -> Result<Finished, Error> {
    let Running { mut program, input, output } = run(launch.command, launch.attempt)?;
    drop(input);
    let finishing = async {
        let output = everything(output).await?;
        std::io::Result::Ok((program.child.wait().await?.code(), output))
    };
    let Ok(Ok((code, output))) = timeout(launch.patience, finishing).await else {
        return Err(Error::ConnectionFailed);
    };
    let attempt = program.attempt.take().ok_or(Error::ConnectionFailed)?;
    Ok(Finished { code, output, attempt })
}

async fn everything(output: impl AsyncRead + Unpin) -> std::io::Result<String> {
    let mut read = Vec::new();
    output.take(ANSWER_LIMIT).read_to_end(&mut read).await?;
    Ok(String::from_utf8_lossy(&read).into_owned())
}

/// 登入 shell 可能在回答前後印別的東西。
pub(crate) fn answer_in<T: serde::de::DeserializeOwned>(output: &str) -> Option<T> {
    let starts = output.match_indices('{').map(|(start, _)| &output[start..]);
    starts
        .filter_map(|text| serde_json::Deserializer::from_str(text).into_iter().next()?.ok())
        .next()
}

/// 主機服務有沒有在執行。`bridge` 是轉送用的指令;不帶權杖,也不碰需要權杖的路徑。
pub(crate) async fn check(bridge: impl Into<Launch>) -> Result<(), Error> {
    let Launch { command, patience, attempt } = bridge.into();
    let Running { program, mut input, output } = run(command, attempt)?;
    let mut output = AfterGreeting::new(output);
    let asking = async {
        input.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await?;
        input.flush().await?;
        let mut start = [0; 5];
        output.read_exact(&mut start).await?;
        std::io::Result::Ok(&start == b"HTTP/")
    };
    let answered = matches!(timeout(patience, asking).await, Ok(Ok(true)));
    drop((input, output));
    let reason = reason(program).await;
    if answered { Ok(()) } else { Err(reason) }
}

/// 換一個裝置權杖。`ssh_pair` 是加入用的指令。
pub(crate) async fn join(ssh_pair: impl Into<Launch>, device_name: &str) -> Result<String, Error> {
    let Launch { command, attempt, .. } = ssh_pair.into();
    let Running { program, mut input, output } = run(command, attempt)?;
    let request = json!({"device_name": device_name, "read_only": false}).to_string();
    let asking = async {
        input.write_all(request.as_bytes()).await?;
        input.shutdown().await?;
        drop(input);
        everything(output).await
    };
    let Ok(Ok(answer)) = timeout(JOIN_TIMEOUT, asking).await else {
        return Err(Error::ConnectionFailed);
    };
    if let Some(paired) = answer_in::<PairResponse>(&answer) {
        return Ok(paired.device_token);
    }
    match answer_in::<ErrorMessage>(&answer) {
        Some(error) => Err(Error::of_host(&error)),
        None => Err(reason(program).await),
    }
}

/// 連上主機服務。`bridge` 是轉送用的指令。
pub(crate) async fn open(bridge: impl Into<Launch>, device_token: &str) -> Result<Wire<String>, Error> {
    let Launch { command, patience, attempt } = bridge.into();
    let Running { mut program, input, output } = run(command, attempt)?;
    let url = "ws://127.0.0.1/v1/ws".parse().map_err(|_| Error::ConnectionFailed)?;
    let request = HttpRequestBuilder::new().header("Authorization", format!("Bearer {device_token}"));
    let options = Options::default().with_limits(direct::MESSAGE_LIMIT, direct::MESSAGE_LIMIT);
    let greeting = WebSocket::handshake_with_request(url, tokio::io::join(AfterGreeting::new(output), input), options, request);
    let Ok(Ok(socket)) = timeout(patience, greeting).await else {
        return Err(reason(program).await);
    };
    let (held, released) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = released.await;
        let _ = timeout(EXIT_TIMEOUT, program.child.wait()).await;
    });
    Ok(carry(socket, Frame::text, held))
}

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
use tokio::task::JoinHandle;
use tokio::time::timeout;
use yawc::{Frame, HttpRequestBuilder, Options, WebSocket};

use crate::connector::{DIAL_TIMEOUT, Wire, carry};
use crate::deadline::Deadline;
use crate::error::Error;
use crate::greeting::AfterGreeting;
use crate::ssh_command::Attempt;
use crate::tailscale_sign_in::{self, Asking, Caller, Heard};
use crate::traffic::TrafficCounter;

const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// 輸入結束之後等程式自己結束的上限;超過就停掉它。
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const ANSWER_LIMIT: u64 = 64 << 10;

/// 要執行的指令,以及等它回答的上限。
pub(crate) struct Launch {
    command: Command,
    deadline: Deadline,
    /// 經 `ssh` 執行時,那一次的紀錄,以及要登入時問誰。
    ssh: Option<(Attempt, Asking)>,
}

impl Launch {
    pub(crate) fn over_ssh(command: Command, patience: Duration, attempt: Attempt, asking: Asking) -> Self {
        Launch {
            command,
            deadline: Deadline::after(patience),
            ssh: Some((attempt, asking)),
        }
    }

    pub(crate) fn waiting(self, patience: Duration) -> Self {
        self.until(Deadline::after(patience))
    }

    pub(crate) fn until(self, deadline: Deadline) -> Self {
        Launch { deadline, ..self }
    }

    /// `caller` 不等了就不再等使用者登入。
    pub(crate) fn on_behalf_of(mut self, caller: Caller) -> Self {
        if let Some((_, asking)) = &mut self.ssh {
            asking.caller = Some(caller);
        }
        self
    }
}

impl From<Command> for Launch {
    fn from(command: Command) -> Self {
        Launch {
            command,
            deadline: Deadline::after(DIAL_TIMEOUT),
            ssh: None,
        }
    }
}

struct Program {
    child: Child,
    ssh: Option<Ssh>,
}

/// 執行中的 `ssh`。
struct Ssh {
    attempt: Attempt,
    banners: JoinHandle<Heard>,
    /// 登入之後放掉,之後印的不再是橫幅。
    logged_in: Option<oneshot::Sender<()>>,
}

impl Program {
    /// `ssh` 還在就連同它執行的跳板機連線一起停掉;它自己結束時會處理。
    fn stop(&self) {
        let Some(ssh) = &self.ssh else {
            return;
        };
        ssh.banners.abort();
        #[cfg(unix)]
        if let Some(group) = self.child.id().and_then(|id| i32::try_from(id).ok()).and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Ssh {
    /// `ssh` 以 `code` 結束之後,它印的橫幅說了什麼;登入得了就不必看。
    async fn heard(&mut self, code: Option<i32>) -> Heard {
        if !Attempt::failed_itself(code) {
            self.banners.abort();
            return Heard::default();
        }
        let heard = timeout(EXIT_TIMEOUT, &mut self.banners).await;
        self.banners.abort();
        heard.ok().and_then(Result::ok).unwrap_or_default()
    }
}

struct Running {
    program: Program,
    input: ChildStdin,
    output: ChildStdout,
    deadline: Deadline,
}

/// 放掉 `Child` 就停掉程式。
fn run(launch: Launch) -> Result<Running, Error> {
    let Launch { mut command, deadline, ssh } = launch;
    let errors = if ssh.is_some() { Stdio::piped() } else { Stdio::null() };
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(errors).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(|error| match error.kind() {
        ErrorKind::NotFound if ssh.is_some() => Error::SshNotInstalled,
        ErrorKind::NotFound => Error::HostNotInstalled,
        _ => Error::ConnectionFailed,
    })?;
    let ssh = ssh.zip(child.stderr.take()).map(|((attempt, asking), errors)| {
        let (logged_in, is_logged_in) = oneshot::channel();
        Ssh {
            attempt,
            banners: tokio::spawn(tailscale_sign_in::listen(asking, deadline.clone(), errors, is_logged_in)),
            logged_in: Some(logged_in),
        }
    });
    match (child.stdin.take(), child.stdout.take()) {
        (Some(input), Some(output)) => Ok(Running {
            program: Program { child, ssh },
            input,
            output,
            deadline,
        }),
        _ => Err(Error::ConnectionFailed),
    }
}

/// 輸入輸出都放掉之後,程式為什麼連不上。
async fn reason(mut program: Program) -> Error {
    match (timeout(EXIT_TIMEOUT, program.child.wait()).await, &mut program.ssh) {
        (Ok(Ok(status)), Some(ssh)) => {
            let heard = ssh.heard(status.code()).await;
            ssh.attempt.explain(status.code(), heard)
        }
        (Ok(Ok(status)), None) if status.code() == Some(i32::from(direct::BRIDGE_NOT_RUNNING)) => Error::HostNotRunning,
        _ => Error::ConnectionFailed,
    }
}

/// 執行完的 `ssh`。
pub(crate) struct Finished {
    /// 遠端指令的結束碼;沒有登入或途中斷線時是原因。
    pub(crate) outcome: Result<i32, Error>,
    pub(crate) output: String,
    pub(crate) attempt: Attempt,
}

/// 不給輸入,等 `ssh` 執行完。沒有等到使用者登入(包括等登入逾時)時 `outcome` 是原因;一般的逾時直接是錯誤。
pub(crate) async fn finish(launch: Launch) -> Result<Finished, Error> {
    let Running {
        mut program,
        input,
        output,
        deadline,
    } = run(launch)?;
    drop(input);
    let finishing = async {
        let output = everything(output).await?;
        std::io::Result::Ok((program.child.wait().await?.code(), output))
    };
    let finished = deadline.limit(finishing).await;
    if !matches!(finished, Ok(Ok(_))) {
        program.stop();
    }
    let mut ssh = program.ssh.take().ok_or(Error::ConnectionFailed)?;
    let (outcome, output) = match finished {
        Ok(Ok((code, output))) => {
            let heard = ssh.heard(code).await;
            (ssh.attempt.outcome(code, heard), output)
        }
        Ok(Err(_)) | Err(Error::ConnectionFailed) => return Err(Error::ConnectionFailed),
        Err(reason) => (Err(reason), String::new()),
    };
    Ok(Finished {
        outcome,
        output,
        attempt: ssh.attempt,
    })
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
    let Running {
        program,
        mut input,
        output,
        deadline,
    } = run(bridge.into())?;
    let mut output = AfterGreeting::new(output);
    let asking = async {
        input.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await?;
        input.flush().await?;
        let mut start = [0; 5];
        output.read_exact(&mut start).await?;
        std::io::Result::Ok(&start == b"HTTP/")
    };
    let answered = match deadline.limit(asking).await {
        Ok(answer) => matches!(answer, Ok(true)),
        Err(Error::ConnectionFailed) => false,
        Err(reason) => return Err(reason),
    };
    drop((input, output));
    let reason = reason(program).await;
    if answered { Ok(()) } else { Err(reason) }
}

/// 換一個裝置權杖。`ssh_pair` 是加入用的指令。
pub(crate) async fn join(ssh_pair: impl Into<Launch>, device_name: &str) -> Result<String, Error> {
    let Running {
        program,
        mut input,
        output,
        deadline,
    } = run(ssh_pair.into().waiting(JOIN_TIMEOUT))?;
    let request = json!({"device_name": device_name, "read_only": false}).to_string();
    let asking = async {
        input.write_all(request.as_bytes()).await?;
        input.shutdown().await?;
        drop(input);
        everything(output).await
    };
    let answer = deadline.limit(asking).await?.map_err(|_| Error::ConnectionFailed)?;
    if let Some(paired) = answer_in::<PairResponse>(&answer) {
        return Ok(paired.device_token);
    }
    match answer_in::<ErrorMessage>(&answer) {
        Some(error) => Err(Error::of_host(&error)),
        None => Err(reason(program).await),
    }
}

/// 連上主機服務。`bridge` 是轉送用的指令。
pub(crate) async fn open(bridge: impl Into<Launch>, device_token: &str, traffic: TrafficCounter) -> Result<Wire<String>, Error> {
    let Running {
        mut program,
        input,
        output,
        deadline,
    } = run(bridge.into())?;
    let url = "ws://127.0.0.1/v1/ws".parse().map_err(|_| Error::ConnectionFailed)?;
    let request = HttpRequestBuilder::new().header("Authorization", format!("Bearer {device_token}"));
    let options = Options::default().with_limits(direct::MESSAGE_LIMIT, direct::MESSAGE_LIMIT);
    let greeting = WebSocket::handshake_with_request(url, tokio::io::join(AfterGreeting::new(output), input), options, request);
    let socket = match deadline.limit(greeting).await {
        Ok(Ok(socket)) => socket,
        Ok(Err(_)) | Err(Error::ConnectionFailed) => return Err(reason(program).await),
        Err(reason) => return Err(reason),
    };
    if let Some(ssh) = &mut program.ssh {
        ssh.logged_in = None;
    }
    let (held, released) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = released.await;
        let _ = timeout(EXIT_TIMEOUT, program.child.wait()).await;
    });
    Ok(carry(socket, Frame::text, held, traffic))
}

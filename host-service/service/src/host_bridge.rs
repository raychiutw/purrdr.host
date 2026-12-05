//! 主機橋接(purrdr.ios#ADR-0018):app 以 SSH exec 執行 `purrdr-host-service bridge`,這裡把 stdin／stdout 接到 127.0.0.1 的主機服務。
//! 只搬位元組，上面照跑 WebSocket,授權與協定和 HTTPS 相同。任一側關閉就結束，不留殘留程序。

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use crate::herdr_socket::{Platform, SocketEnvironment};

/// 主機服務沒在跑(沒有 `running.json` 或連不上)時的結束碼。
pub const NOT_RUNNING_EXIT_CODE: u8 = 3;

const USAGE: &str = "usage: purrdr-host-service bridge [--port <port>] [--state-dir <dir>]";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_BUFFER_BYTES: usize = 64 * 1024;

/// 執行橋接到任一側關閉。stdout 是 WebSocket 通道，所有訊息只寫 stderr。
pub fn run(arguments: &[String], platform: Platform, environment: &SocketEnvironment) -> ExitCode {
    let port = match resolve_port(arguments, platform, environment) {
        Ok(port) => port,
        Err(Failure::Usage(message)) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
        Err(Failure::NotRunning(message)) => {
            eprintln!("{message}");
            return ExitCode::from(NOT_RUNNING_EXIT_CODE);
        }
    };
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let service = match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
        Ok(service) => service,
        Err(error) => {
            eprintln!("purrdr host service is not running on {address} ({error}); check it with `purrdr status`");
            return ExitCode::from(NOT_RUNNING_EXIT_CODE);
        }
    };
    let _ = service.set_nodelay(true);
    match relay(service) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bridge failed: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Failure {
    Usage(String),
    NotRunning(String),
}

/// `--port` 優先;否則取主機服務資料夾 `running.json` 記的埠(正常關閉時會刪掉，沒有就是沒在跑)。
fn resolve_port(arguments: &[String], platform: Platform, environment: &SocketEnvironment) -> Result<u16, Failure> {
    let mut port = None;
    let mut state_directory = None;
    let mut remaining = arguments.iter();
    while let Some(argument) = remaining.next() {
        let mut value = || remaining.next().ok_or_else(|| Failure::Usage(format!("{argument} needs a value")));
        match argument.as_str() {
            "--port" => {
                let text = value()?;
                port = Some(text.parse().map_err(|_| Failure::Usage(format!("invalid port: {text}")))?);
            }
            "--state-dir" => state_directory = Some(PathBuf::from(value()?)),
            other => return Err(Failure::Usage(format!("unknown argument: {other}"))),
        }
    }
    if let Some(port) = port {
        return Ok(port);
    }
    let state_directory = state_directory
        .or_else(|| crate::state_directory::resolve_state_directory(platform, environment))
        .ok_or_else(|| Failure::Usage("cannot find the home directory; pass --state-dir".to_owned()))?;
    crate::running_service::read(&state_directory).map(|running| running.port).ok_or_else(|| {
        Failure::NotRunning(format!(
            "purrdr host service is not running (no running.json in {}); check it with `purrdr status`",
            state_directory.display()
        ))
    })
}

/// 兩個方向各一條執行緒;先結束的一方決定結束。app 關掉 stdin 時先關寫入端，主機服務才收得到結束。
fn relay(service: TcpStream) -> io::Result<()> {
    let to_service = service.try_clone()?;
    let (ended, first_end) = mpsc::channel();
    let app_ended = ended.clone();
    std::thread::spawn(move || {
        let _ = copy_flushing(&mut io::stdin().lock(), &mut &to_service);
        let _ = to_service.shutdown(Shutdown::Write);
        let _ = app_ended.send(());
    });
    std::thread::spawn(move || {
        let _ = copy_flushing(&mut &service, &mut io::stdout().lock());
        let _ = ended.send(());
    });
    let _ = first_end.recv();
    Ok(())
}

/// 每讀到一塊就寫出並 flush:stdout 預設依行緩衝，二進位資料不能等換行。
fn copy_flushing(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<()> {
    let mut buffer = vec![0u8; RELAY_BUFFER_BYTES];
    loop {
        let length = match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        writer.write_all(&buffer[..length])?;
        writer.flush()?;
    }
}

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
    let (port, bridge_token) = match resolve(arguments, platform, environment) {
        Ok(resolved) => resolved,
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
    match relay(service, bridge_token) {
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

/// 埠與橋接權杖。`--port` 優先;否則取主機服務資料夾 `running.json` 記的埠(正常關閉時會刪掉，沒有就是沒在跑)。
/// 權杖讀主機服務資料夾的 `bridge-token`(#318):讀不到就不標記,橋接照常運作,主機當成 HTTPS。
fn resolve(arguments: &[String], platform: Platform, environment: &SocketEnvironment) -> Result<(u16, Option<String>), Failure> {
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
    let state_directory = state_directory.or_else(|| crate::state_directory::resolve_state_directory(platform, environment));
    let token = state_directory.as_deref().and_then(crate::connection_transport::read_bridge_token);
    if let Some(port) = port {
        return Ok((port, token));
    }
    let state_directory = state_directory.ok_or_else(|| Failure::Usage("cannot find the home directory; pass --state-dir".to_owned()))?;
    crate::running_service::read(&state_directory)
        .map(|running| (running.port, token))
        .ok_or_else(|| {
            Failure::NotRunning(format!(
                "purrdr host service is not running (no running.json in {}); check it with `purrdr status`",
                state_directory.display()
            ))
        })
}

/// 第一個請求標頭的長度上限:超過還沒讀到結尾就原樣轉送,不標記。
const FIRST_REQUEST_HEAD_LIMIT: usize = 16 * 1024;

/// 第一批位元組還可能是 WebSocket 升級請求(`GET …`)就繼續等標頭收完;一看就不是(或已經太長)就立刻原樣轉送,
/// 橋接對其他位元組維持單純的位元組管道,不能因為等一個永遠不會來的標頭結尾而卡住。
fn keep_buffering_first_request(buffered: &[u8]) -> bool {
    const START: &[u8] = b"GET ";
    let compared = buffered.len().min(START.len());
    buffered[..compared] == START[..compared] && buffered.len() < FIRST_REQUEST_HEAD_LIMIT
}

/// 在完整的 HTTP 請求標頭的請求行之後加 `X-Purrdr-Bridge`(主機服務據此認出 SSH 橋接);標頭還不完整回 None。
fn with_bridge_header(buffered: &[u8], token: &str) -> Option<Vec<u8>> {
    let head_end = buffered.windows(4).position(|window| window == b"\r\n\r\n")?;
    let line_end = buffered[..head_end].windows(2).position(|window| window == b"\r\n")? + 2;
    let mut marked = Vec::with_capacity(buffered.len() + token.len() + 24);
    marked.extend_from_slice(&buffered[..line_end]);
    marked.extend_from_slice(format!("{}: {token}\r\n", crate::connection_transport::BRIDGE_HEADER).as_bytes());
    marked.extend_from_slice(&buffered[line_end..]);
    Some(marked)
}

/// 把 app 送來的第一個請求標頭加上橋接標記後轉給主機服務,之後原樣搬位元組。
fn copy_app_to_service(reader: &mut impl Read, writer: &mut impl Write, token: Option<&str>) -> io::Result<()> {
    if let Some(token) = token {
        let mut buffered = Vec::new();
        let mut chunk = vec![0u8; RELAY_BUFFER_BYTES];
        loop {
            let length = match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(length) => length,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            buffered.extend_from_slice(&chunk[..length]);
            if let Some(marked) = with_bridge_header(&buffered, token) {
                buffered = marked;
                break;
            }
            if !keep_buffering_first_request(&buffered) {
                break;
            }
        }
        writer.write_all(&buffered)?;
        writer.flush()?;
    }
    copy_flushing(reader, writer)
}

/// 兩個方向各一條執行緒;先結束的一方決定結束。app 關掉 stdin 時先關寫入端，主機服務才收得到結束。
fn relay(service: TcpStream, bridge_token: Option<String>) -> io::Result<()> {
    let to_service = service.try_clone()?;
    let (ended, first_end) = mpsc::channel();
    let app_ended = ended.clone();
    std::thread::spawn(move || {
        let _ = copy_app_to_service(&mut io::stdin().lock(), &mut &to_service, bridge_token.as_deref());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bridge_header_goes_right_after_the_request_line_of_a_complete_head() {
        let head = b"GET /v1/ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n\r\nrest";
        let marked = with_bridge_header(head, "tok").unwrap();
        assert_eq!(
            String::from_utf8(marked).unwrap(),
            "GET /v1/ws HTTP/1.1\r\nx-purrdr-bridge: tok\r\nHost: x\r\nUpgrade: websocket\r\n\r\nrest"
        );
    }

    #[test]
    fn only_something_that_may_be_a_get_request_is_held_back_until_its_head_is_complete() {
        assert!(keep_buffering_first_request(b"G"));
        assert!(keep_buffering_first_request(b"GET /v1/ws HTTP/1.1\r\nHo"));
        assert!(!keep_buffering_first_request(b"\x16\x03\x01"), "不是 HTTP:立刻轉送");
        assert!(!keep_buffering_first_request(b"POST / HTTP/1.1\r\n"));
        assert!(!keep_buffering_first_request(&[0u8, 1, 2, 3]));
        let long = [b"GET /".to_vec(), vec![b'a'; FIRST_REQUEST_HEAD_LIMIT]].concat();
        assert!(!keep_buffering_first_request(&long), "標頭太長:原樣轉送");
    }

    #[test]
    fn an_incomplete_head_is_left_alone_until_it_is_complete() {
        assert!(with_bridge_header(b"GET /v1/ws HTTP/1.1\r\nHost: x\r\n", "tok").is_none());
        assert!(with_bridge_header(b"", "tok").is_none());
    }

    #[test]
    fn the_first_request_gets_the_header_even_when_it_arrives_in_pieces_and_the_rest_is_untouched() {
        struct Pieces(Vec<Vec<u8>>);
        impl Read for Pieces {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let piece = self.0.remove(0);
                buffer[..piece.len()].copy_from_slice(&piece);
                Ok(piece.len())
            }
        }
        let mut reader = Pieces(vec![b"GET / HTTP/1.1\r\nHo".to_vec(), b"st: x\r\n\r\n".to_vec(), b"\r\n\r\nbinary".to_vec()]);
        let mut written = Vec::new();
        copy_app_to_service(&mut reader, &mut written, Some("tok")).unwrap();
        assert_eq!(written, b"GET / HTTP/1.1\r\nx-purrdr-bridge: tok\r\nHost: x\r\n\r\n\r\n\r\nbinary");
        let mut plain = Vec::new();
        copy_app_to_service(&mut Pieces(vec![b"abc".to_vec()]), &mut plain, None).unwrap();
        assert_eq!(plain, b"abc");
    }
}

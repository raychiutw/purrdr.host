//! 連 Codex 共用 daemon 的 control socket:unix 用 unix socket;Windows 用 AF_UNIX(raychiutw/purrdr.host#242)。

use std::io;
use std::path::Path;

/// 連上 control socket 後的串流。
#[cfg(unix)]
pub type ControlStream = tokio::net::UnixStream;
/// 連上 control socket 後的串流:AF_UNIX socket 包成 tokio 的 `TcpStream`(只用到通用的讀寫與輪詢)。
#[cfg(windows)]
pub type ControlStream = tokio::net::TcpStream;

/// 連上 daemon 的 control socket。
#[cfg(unix)]
pub async fn connect(path: &Path) -> io::Result<ControlStream> {
    tokio::net::UnixStream::connect(path).await
}

/// 連上 daemon 的 control socket。WinSock 的 `connect` 是阻塞呼叫(daemon 沒回應時可能卡很久),
/// 放進 `spawn_blocking`,不佔住 tokio 的工作執行緒。
#[cfg(windows)]
pub async fn connect(path: &Path) -> io::Result<ControlStream> {
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "control socket 路徑不是 UTF-8"))?
        .to_owned();
    let stream = tokio::task::spawn_blocking(move || connect_blocking(&path))
        .await
        .map_err(|error| io::Error::other(error.to_string()))??;
    stream.set_nonblocking(true)?;
    tokio::net::TcpStream::from_std(stream)
}

#[cfg(windows)]
#[allow(unsafe_code)] // 只有這個函式:WinSock 的 AF_UNIX 呼叫。
fn connect_blocking(path: &str) -> io::Result<std::net::TcpStream> {
    use std::os::windows::io::FromRawSocket;

    use windows_sys::Win32::Networking::WinSock::{
        AF_UNIX, INVALID_SOCKET, SOCK_STREAM, SOCKADDR, SOCKADDR_UN, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA, WSAGetLastError, WSASocketW,
        WSAStartup, connect as winsock_connect,
    };

    let mut address = SOCKADDR_UN {
        sun_family: AF_UNIX,
        sun_path: [0; 108],
    };
    if path.len() >= address.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "control socket 路徑太長"));
    }
    for (slot, byte) in address.sun_path.iter_mut().zip(path.bytes()) {
        *slot = byte as _;
    }
    let length = (size_of::<u16>() + path.len() + 1) as i32;
    // SAFETY:WSAStartup 可重複呼叫(有參照計數);socket 建好立刻交給 TcpStream 擁有，任何錯誤都會關掉它。
    unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        // 回傳值是錯誤碼(0 為成功),不能忽略:啟動失敗後的 socket 呼叫都會失敗，而且原因不明。
        let started = WSAStartup(0x0202, &mut data);
        if started != 0 {
            return Err(io::Error::from_raw_os_error(started));
        }
        let socket = WSASocketW(
            AF_UNIX as i32,
            SOCK_STREAM,
            0,
            std::ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        );
        if socket == INVALID_SOCKET {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        let stream = std::net::TcpStream::from_raw_socket(socket as u64);
        if winsock_connect(socket, (&raw const address).cast::<SOCKADDR>(), length) != 0 {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        Ok(stream)
    }
}

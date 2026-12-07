//! 假 Codex daemon 的 control socket 傳輸:unix 用 tokio 的 unix socket;Windows 用 AF_UNIX(raychiutw/purrdr.host#242)。

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
pub type Stream = tokio::net::UnixStream;
#[cfg(windows)]
pub type Stream = tokio::net::TcpStream;

/// 放 control socket 的暫存資料夾:AF_UNIX 路徑有長度上限(macOS 104 bytes),unix 放在短的 /tmp 底下。
pub fn short_temp_dir() -> tempfile::TempDir {
    #[cfg(unix)]
    return tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    return tempfile::tempdir().unwrap();
}

#[cfg(unix)]
pub struct Listener(tokio::net::UnixListener);

#[cfg(unix)]
impl Listener {
    pub fn bind(path: &Path) -> Self {
        Self(tokio::net::UnixListener::bind(path).unwrap())
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        self.0.accept().await.map(|(stream, _)| stream)
    }
}

#[cfg(unix)]
pub async fn connect(path: &Path) -> Stream {
    tokio::net::UnixStream::connect(path).await.unwrap()
}

#[cfg(windows)]
pub use windows::{Listener, connect};

#[cfg(windows)]
#[allow(unsafe_code)] // 只有這個模組:WinSock 的 AF_UNIX 呼叫。
mod windows {
    use std::io;
    use std::os::windows::io::{AsRawSocket, FromRawSocket};
    use std::path::Path;
    use std::time::Duration;

    use windows_sys::Win32::Networking::WinSock::{
        AF_UNIX, INVALID_SOCKET, SOCKADDR, SOCKADDR_UN, SOCK_STREAM, SOCKET, SOMAXCONN, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA, WSAEWOULDBLOCK,
        WSAGetLastError, WSASocketW, WSAStartup, accept, bind, connect as connect_socket, listen,
    };

    use super::Stream;

    /// 非阻塞的 AF_UNIX listener;`accept` 以短間隔輪詢，可隨所在工作被 abort。
    pub struct Listener(std::net::TcpListener);

    impl Listener {
        pub fn bind(path: &Path) -> Self {
            let socket = new_socket();
            let listener = unsafe { std::net::TcpListener::from_raw_socket(socket as u64) };
            let (address, length) = address_of(path);
            unsafe {
                assert_eq!(bind(socket, &address as *const SOCKADDR_UN as *const SOCKADDR, length), 0, "bind 失敗:{}", WSAGetLastError());
                assert_eq!(listen(socket, SOMAXCONN as i32), 0, "listen 失敗:{}", WSAGetLastError());
            }
            listener.set_nonblocking(true).unwrap();
            Self(listener)
        }

        pub async fn accept(&self) -> io::Result<Stream> {
            loop {
                let accepted = unsafe { accept(self.0.as_raw_socket() as SOCKET, std::ptr::null_mut(), std::ptr::null_mut()) };
                if accepted != INVALID_SOCKET {
                    let stream = unsafe { std::net::TcpStream::from_raw_socket(accepted as u64) };
                    stream.set_nonblocking(true)?;
                    return tokio::net::TcpStream::from_std(stream);
                }
                let error = unsafe { WSAGetLastError() };
                if error != WSAEWOULDBLOCK {
                    return Err(io::Error::from_raw_os_error(error));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    pub async fn connect(path: &Path) -> Stream {
        let socket = new_socket();
        let stream = unsafe { std::net::TcpStream::from_raw_socket(socket as u64) };
        let (address, length) = address_of(path);
        let connected = unsafe { connect_socket(socket, &address as *const SOCKADDR_UN as *const SOCKADDR, length) };
        assert_eq!(connected, 0, "connect 失敗:{}", unsafe { WSAGetLastError() });
        stream.set_nonblocking(true).unwrap();
        tokio::net::TcpStream::from_std(stream).unwrap()
    }

    fn new_socket() -> SOCKET {
        unsafe {
            let mut data: WSADATA = std::mem::zeroed();
            WSAStartup(0x0202, &mut data);
            let socket = WSASocketW(AF_UNIX as i32, SOCK_STREAM, 0, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
            assert_ne!(socket, INVALID_SOCKET, "建立 AF_UNIX socket 失敗:{}", WSAGetLastError());
            socket
        }
    }

    fn address_of(path: &Path) -> (SOCKADDR_UN, i32) {
        let bytes = path.to_str().expect("socket 路徑要是 UTF-8").as_bytes();
        let mut address: SOCKADDR_UN = unsafe { std::mem::zeroed() };
        address.sun_family = AF_UNIX;
        assert!(bytes.len() < address.sun_path.len(), "socket 路徑太長:{}", path.display());
        for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
            *slot = *byte as _;
        }
        (address, (std::mem::size_of_val(&address.sun_family) + bytes.len() + 1) as i32)
    }
}

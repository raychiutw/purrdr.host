//! 主機取檔:讀 Agent 碰過的檔案。只有讀取;能不能讀由主機決定。

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_protocol::{ClientMessage, FileRead, FileStat, FileStatus, MAXIMUM_FILE_SIZE, ServerMessage};

use crate::capability::Capability;
use crate::error::Error;
use crate::host::{Host, REQUEST_TIMEOUT};

/// 上傳與讀取的檔案最多幾 bytes。
pub const FILE_LIMIT: u64 = MAXIMUM_FILE_SIZE;
/// 一次傳多少;越小進度越細,也越不會在慢的網路上逾時。
pub(crate) const CHUNK_BYTES: usize = 512 * 1024;
/// 傳一塊的上限,包括途中重新連線。
pub(crate) const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);

/// 主機上可以讀的一個檔案,是查詢當下的版本。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostFile {
    /// 主機上的完整路徑。
    pub path: String,
    pub size: u64,
    version: String,
}

fn readable(status: FileStatus, size: Option<u64>) -> Result<(), Error> {
    match status {
        FileStatus::File => Ok(()),
        FileStatus::Missing => Err(Error::FileNotFound),
        FileStatus::NotRegularFile => Err(Error::NotAFile),
        FileStatus::Denied => Err(Error::FileNotAllowed),
        FileStatus::TooLarge => Err(Error::FileTooLarge { size }),
        FileStatus::Unreadable | FileStatus::Unrecognized => Err(Error::FileUnreadable),
    }
}

pub(crate) async fn find(host: &Host, path: &str) -> Result<HostFile, Error> {
    let ask = |request_id| {
        ClientMessage::FileStat(FileStat {
            request_id,
            path: path.to_owned(),
        })
    };
    let ServerMessage::FileStatResult(found) = host.read_within(REQUEST_TIMEOUT, Capability::Files, Error::FileNotAllowed, ask).await? else {
        return Err(Error::ConnectionFailed);
    };
    let size = found.size.and_then(|size| u64::try_from(size).ok());
    readable(found.status, size)?;
    let (Some(size), Some(version)) = (size, found.version) else {
        return Err(Error::FileUnreadable);
    };
    Ok(HostFile {
        path: path.to_owned(),
        size,
        version,
    })
}

pub(crate) async fn read(host: &Host, file: &HostFile, mut progress: impl FnMut(u64)) -> Result<Vec<u8>, Error> {
    let mut content = Vec::new();
    loop {
        let ask = |request_id| {
            ClientMessage::FileRead(FileRead {
                request_id,
                path: file.path.clone(),
                version: file.version.clone(),
                offset: content.len() as i64,
                length: CHUNK_BYTES as i64,
            })
        };
        let ServerMessage::FileReadResult(read) = host.read_within(CHUNK_TIMEOUT, Capability::Files, Error::FileNotAllowed, ask).await? else {
            return Err(Error::ConnectionFailed);
        };
        readable(read.status, read.size.and_then(|size| u64::try_from(size).ok()))?;
        let chunk = read.bytes.and_then(|bytes| STANDARD.decode(bytes).ok()).ok_or(Error::FileUnreadable)?;
        content.extend_from_slice(&chunk);
        let read = content.len() as u64;
        progress(read);
        if read == file.size {
            return Ok(content);
        }
        if chunk.is_empty() || read > file.size {
            return Err(Error::FileChanged);
        }
    }
}

//! 上傳到主機:要附在訊息裡的圖片與檔案。先上傳拿到 [`Attachment`],再放進 [`OutgoingMessage`](crate::OutgoingMessage) 送出;沒有上傳成功就沒有東西可以附。

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use purrdr_protocol::{ClientMessage, FileUploadChunk, FileUploadStart, ServerMessage};

use crate::capability::Capability;
use crate::error::Error;
use crate::files::{CHUNK_BYTES, CHUNK_TIMEOUT, FILE_LIMIT};
use crate::host::Host;

/// 已經在主機上的附件。主機會在七天後刪掉。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub(crate) path: String,
}

impl Attachment {
    /// 主機上的完整路徑,檔名由主機取。
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// 沒有做完時什麼都沒有送給 Agent;主機在連線結束時刪掉傳到一半的。
pub(crate) async fn upload(host: &Host, content: &[u8], extension: Option<&str>, mut progress: impl FnMut(u64)) -> Result<Attachment, Error> {
    host.may_write()?;
    host.require(Capability::Attachments)?;
    let size = i64::try_from(content.len()).map_err(|_| Error::FileTooLarge { size: None })?;
    if content.len() as u64 > FILE_LIMIT {
        return Err(Error::FileTooLarge {
            size: Some(content.len() as u64),
        });
    }
    let extension = extension.filter(|extension| (1..=16).contains(&extension.len()) && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let start = |request_id| {
        ClientMessage::FileUploadStart(FileUploadStart {
            request_id,
            size,
            extension: extension.map(str::to_owned),
        })
    };
    let ServerMessage::FileUploadStartResult(started) = ask(host, start).await? else {
        return Err(Error::UploadFailed);
    };
    let mut sent = 0;
    loop {
        let chunk = &content[sent..content.len().min(sent + CHUNK_BYTES)];
        let send = |request_id| {
            ClientMessage::FileUploadChunk(FileUploadChunk {
                request_id,
                upload_id: started.upload_id.clone(),
                offset: sent as i64,
                bytes: STANDARD.encode(chunk),
            })
        };
        let ServerMessage::FileUploadChunkResult(received) = ask(host, send).await? else {
            return Err(Error::UploadFailed);
        };
        sent += chunk.len();
        progress(sent as u64);
        match received.path {
            Some(path) => return Ok(Attachment { path }),
            None if sent == content.len() => return Err(Error::UploadFailed),
            None => {}
        }
    }
}

/// 上傳到一半不會影響任何東西,所以結果不明也只是沒有傳完。
async fn ask(host: &Host, message: impl FnOnce(String) -> ClientMessage) -> Result<ServerMessage, Error> {
    let answer = host.change(Capability::Attachments, CHUNK_TIMEOUT, Error::UploadFailed, message).await;
    answer.map_err(|error| match error {
        Error::OutcomeUnknown => Error::UploadFailed,
        error => error,
    })
}

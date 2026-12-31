//! 讀寫允許的根目錄裡的文字檔。範圍同 [`crate::file_management`]。

use purrdr_protocol::{ClientMessage, FilesTextRead, FilesTextWrite, FilesTextWriteResult, FilesTextWriteStatus, ServerMessage};

use crate::capability::Capability;
use crate::error::Error;
use crate::files::CHUNK_TIMEOUT;
use crate::host::Host;

/// 文字檔最多幾 bytes。協定寫定的值,主機回報的 [`AllowedRoots::text_limit`](crate::AllowedRoots::text_limit) 相同。
pub const TEXT_LIMIT: u64 = 1024 * 1024;

/// 主機上一個 UTF-8 文字檔,是讀取當下的內容。
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TextFile {
    /// 完整路徑。
    pub path: String,
    /// 原樣的內容,包括換行的種類。
    pub text: String,
    pub version: TextVersion,
}

/// 不含內容。
impl std::fmt::Debug for TextFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextFile")
            .field("path", &self.path)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// 檔案內容的版本;內容相同版本就相同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextVersion(String);

/// 存回的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextSave {
    /// 存好了,是新的版本。
    Saved(TextVersion),
    /// 主機上的檔案已經改過,沒有寫;這是它現在的版本。使用者看過之後仍要蓋掉,就拿它再存一次。
    Changed(TextVersion),
}

pub(crate) async fn read(host: &Host, path: &str) -> Result<TextFile, Error> {
    let ask = |request_id| {
        ClientMessage::FilesTextRead(FilesTextRead {
            request_id,
            path: path.to_owned(),
        })
    };
    let read = host.read_within(CHUNK_TIMEOUT, Capability::FileManagement, Error::InvalidFolder, ask);
    let ServerMessage::FilesTextReadResult(read) = read.await.map_err(about_text)? else {
        return Err(Error::ConnectionFailed);
    };
    Ok(TextFile {
        path: path.to_owned(),
        text: read.text,
        version: TextVersion(read.version),
    })
}

pub(crate) async fn save(host: &Host, path: &str, text: &str, over: &TextVersion) -> Result<TextSave, Error> {
    let written = write(host, path, text, Some(over)).await?;
    match written.status {
        FilesTextWriteStatus::Written => Ok(TextSave::Saved(TextVersion(written.version))),
        FilesTextWriteStatus::VersionMismatch => Ok(TextSave::Changed(TextVersion(written.version))),
        FilesTextWriteStatus::Unrecognized => Err(Error::OutcomeUnknown),
    }
}

pub(crate) async fn create(host: &Host, path: &str, text: &str) -> Result<TextVersion, Error> {
    let written = write(host, path, text, None).await?;
    match written.status {
        FilesTextWriteStatus::Written => Ok(TextVersion(written.version)),
        FilesTextWriteStatus::VersionMismatch | FilesTextWriteStatus::Unrecognized => Err(Error::OutcomeUnknown),
    }
}

async fn write(host: &Host, path: &str, text: &str, over: Option<&TextVersion>) -> Result<FilesTextWriteResult, Error> {
    let size = text.len() as u64;
    if size > TEXT_LIMIT {
        return Err(Error::TextTooLarge { size: Some(size) });
    }
    let ask = |request_id| {
        ClientMessage::FilesTextWrite(FilesTextWrite {
            request_id,
            path: path.to_owned(),
            text: text.to_owned(),
            expected_version: over.map(|version| version.0.clone()),
        })
    };
    let written = host.change(Capability::FileManagement, CHUNK_TIMEOUT, Error::InvalidFolder, ask);
    match written.await.map_err(about_text)? {
        ServerMessage::FilesTextWriteResult(written) => Ok(written),
        _ => Err(Error::OutcomeUnknown),
    }
}

fn about_text(reason: Error) -> Error {
    match reason {
        Error::FileTooLarge { size } => Error::TextTooLarge { size },
        reason => reason,
    }
}

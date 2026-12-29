//! 對話裡只有摘錄的工具結果的全文,一次一頁。

use purrdr_protocol::{ClientMessage, ConversationToolOutput, ServerMessage};

use crate::capability::Capability;
use crate::conversation::{ConversationId, locate_path};
use crate::error::Error;
use crate::host::Host;
use crate::message::OutputId;

const PAGE_BYTES: i64 = 256 * 1024;

/// 一頁全文,主機已遮蔽像密碼或金鑰的內容。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutputPage {
    /// 最多 256 KiB;不切在字元中間,但可能切在一行中間。
    pub text: String,
    /// 下一頁從哪裡讀;讀完了是空的。
    pub next: Option<u64>,
    /// 全文的大小(byte)。
    pub total_bytes: u64,
}

pub(crate) async fn read(host: &Host, conversation: &ConversationId, output: &OutputId, from: u64) -> Result<OutputPage, Error> {
    host.require(Capability::ToolOutput)?;
    let offset = i64::try_from(from).map_err(|_| Error::OutputGone)?;
    let path = locate_path(host, conversation).await?;
    let ask = |request_id| {
        ClientMessage::ConversationToolOutput(ConversationToolOutput {
            request_id,
            path,
            source: output.0.clone(),
            offset: Some(offset),
            max_bytes: Some(PAGE_BYTES),
        })
    };
    let page = host.read(Capability::ToolOutput, Error::OutputGone, ask).await;
    match page.map_err(|error| if error == Error::SessionGone { Error::OutputGone } else { error })? {
        ServerMessage::ConversationToolOutputResult(page) => Ok(OutputPage {
            text: page.text,
            next: page.next_offset.and_then(|next| u64::try_from(next).ok()),
            total_bytes: u64::try_from(page.total_bytes).unwrap_or_default(),
        }),
        _ => Err(Error::ConnectionFailed),
    }
}

//! 工具執行中的輸出。主機不會推送,由 client 定時問;沒有變就不重送文字,放掉就不再問。

use std::time::Duration;

use purrdr_protocol::{ClientMessage, ConversationRunningOutput, ConversationRunningOutputResult, RunningOutputState, ServerMessage};
use tokio::time::sleep;

use crate::capability::Capability;
use crate::conversation::{ConversationId, locate_path};
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet};

const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RunningOutput {
    Running(OutputSoFar),
    /// 跑完了,不會再有變化。空的時候完整結果在對話的 [`Part::ToolResult`](crate::Part::ToolResult);在背景執行的指令對話裡只有啟動的說明,輸出在這裡。
    Finished(Option<OutputSoFar>),
    /// 主機讀不到這個呼叫執行中的輸出:Agent 沒有留下,或分不出是哪一份。剛開始執行時可能還沒有,之後變得讀得到會再告訴你。
    Unsupported,
}

/// 到現在為止的輸出,主機已遮蔽像密碼或金鑰的內容。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutputSoFar {
    /// 最後的一段,最多約 64 KiB,從一行的開頭開始。每次都是整段,不是新增的部分。
    pub text: String,
    /// `text` 前面還有沒送來的輸出。
    pub is_partial: bool,
    /// 全部輸出有幾行,包括沒送來的;太大而主機沒有數時是空的。
    pub lines: Option<u64>,
    /// 全部輸出有幾 bytes。
    pub total_bytes: u64,
}

/// 開著的執行中輸出。放掉就停止。
pub struct RunningOutputUpdates(Feed<RunningOutput>);

impl RunningOutputUpdates {
    pub(crate) fn start(host: Host, conversation: ConversationId, call: String) -> Self {
        RunningOutputUpdates(Feed::start(
            host,
            Reader {
                conversation,
                call,
                told: None,
            },
        ))
    }

    /// 下一次變化,先是現在的樣子。錯誤表示暫時讀不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<RunningOutput, Error>> {
        self.0.next().await
    }
}

struct Reader {
    conversation: ConversationId,
    call: String,
    told: Option<RunningOutput>,
}

impl Follow for Reader {
    type Update = RunningOutput;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<RunningOutput>) -> Result<(), Error> {
        host.require(Capability::RunningOutput)?;
        let mut path = locate_path(host, &self.conversation).await?;
        let mut is_just_located = true;
        let mut known: Option<(String, OutputSoFar)> = None;
        loop {
            let ask = |request_id| {
                ClientMessage::ConversationRunningOutput(ConversationRunningOutput {
                    request_id,
                    path: path.clone(),
                    call_id: self.call.clone(),
                    known_version: known.as_ref().map(|(version, _)| version.clone()),
                })
            };
            let read = match host.request(ask).await? {
                ServerMessage::ConversationRunningOutputResult(read) => read,
                ServerMessage::ErrorMessage(_) if !is_just_located => {
                    path = locate_path(host, &self.conversation).await?;
                    is_just_located = true;
                    continue;
                }
                ServerMessage::ErrorMessage(error) => return Err(Error::of_host(&error)),
                _ => return Err(Error::ConnectionFailed),
            };
            is_just_located = false;
            let state = read.state;
            known = match (read.version.clone(), known) {
                (Some(version), Some((same, output))) if version == same => Some((same, output)),
                (Some(version), _) => OutputSoFar::of(read).map(|output| (version, output)),
                (None, _) => None,
            };
            let output = known.as_ref().map(|(_, output)| output.clone());
            let now = match (state, output) {
                (RunningOutputState::Finished, output) => RunningOutput::Finished(output),
                (RunningOutputState::Running, Some(output)) => RunningOutput::Running(output),
                _ => RunningOutput::Unsupported,
            };
            if self.told.as_ref() != Some(&now) || outlet.is_in_trouble() {
                self.told = Some(now.clone());
                outlet.publish(now).await;
            }
            if state == RunningOutputState::Finished {
                host.gone().await;
                return Ok(());
            }
            sleep(POLL).await;
        }
    }
}

impl OutputSoFar {
    fn of(read: ConversationRunningOutputResult) -> Option<Self> {
        Some(OutputSoFar {
            text: read.text?,
            is_partial: read.is_partial == Some(true),
            lines: read.line_count.and_then(|lines| u64::try_from(lines).ok()),
            total_bytes: read.total_bytes.and_then(|bytes| u64::try_from(bytes).ok()).unwrap_or_default(),
        })
    }
}

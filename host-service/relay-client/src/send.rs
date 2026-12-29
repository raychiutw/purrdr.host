//! 送訊息給 Agent。每一則帶自己的識別碼,重送時主機不會再做一次。

use std::sync::Arc;
use std::time::Duration;

use purrdr_protocol::{AgentPrompt, AgentStatus, ClientMessage, PromptWait, ServerMessage};

use crate::attachments::Attachment;
use crate::chats::Chat;
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::ReadyAgent;

/// 主機等 Agent 反應的時間。
const REACTION_WAIT_MS: i64 = 8000;
/// 等結果的上限,包括主機等反應與途中重新連線。
const SEND_TIMEOUT: Duration = Duration::from_secs(45);

/// 要送的一則訊息。同一則可以放心再送;改了內容就是新的一則。
#[derive(Clone)]
pub struct OutgoingMessage {
    pane: String,
    text: String,
    expected_session: Option<String>,
    key: String,
    is_first: bool,
}

/// 主機收下了這則訊息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Agent 有反應。
    Confirmed,
    /// 交給 Agent 了,但主機沒看到反應。
    Sent,
}

impl std::fmt::Debug for OutgoingMessage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("OutgoingMessage").finish_non_exhaustive()
    }
}

impl OutgoingMessage {
    /// 給 `chat` 現在的對話;送出前主機會確認對話沒換。
    pub fn to(chat: &Chat, text: impl Into<String>) -> Result<Self, Error> {
        Ok(OutgoingMessage {
            pane: chat.id.0.clone(),
            text: text.into(),
            expected_session: chat.conversation.as_ref().and_then(|conversation| conversation.session().map(str::to_owned)),
            key: new_key()?,
            is_first: false,
        })
    }

    /// 給剛啟動的 Agent 的第一則訊息;它的對話這時還沒出現在聊天列表。
    pub fn first(agent: &ReadyAgent, text: impl Into<String>) -> Result<Self, Error> {
        Ok(OutgoingMessage {
            pane: agent.pane().0.clone(),
            text: text.into(),
            expected_session: None,
            key: new_key()?,
            is_first: true,
        })
    }

    /// 附上已經上傳的檔案,照順序接在文字後面;文字可以是空的。每次呼叫都是新的一則。
    pub fn with(mut self, attachments: &[Attachment]) -> Result<Self, Error> {
        for attachment in attachments {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(&attachment.path);
        }
        self.key = new_key()?;
        Ok(self)
    }
}

/// 重送時讓主機認得是同一件事的識別碼。
pub(crate) fn new_key() -> Result<String, Error> {
    let mut key = [0; 16];
    getrandom::fill(&mut key).map_err(|_| Error::ConnectionFailed)?;
    Ok(key.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) async fn send(host: &Host, message: &OutgoingMessage) -> Result<Delivery, Error> {
    host.may_write()?;
    let waited = expects_reaction(&message.text);
    let wait = waited.then(|| PromptWait {
        until: vec![AgentStatus::Working, AgentStatus::Blocked],
        timeout_ms: REACTION_WAIT_MS,
    });
    let prompt = |request_id| {
        ClientMessage::AgentPrompt(AgentPrompt {
            request_id,
            pane_id: message.pane.clone(),
            text: message.text.clone(),
            wait,
            expected_session: message.expected_session.clone(),
            expected_screen: None,
            idempotency_key: Some(message.key.clone()),
        })
    };
    match host.ask(SEND_TIMEOUT, &Arc::default(), prompt).await? {
        ServerMessage::AgentPromptResult(result) => {
            // 主機沒有另外確認,而且不是只寫進終端機,就是 herdr 等到反應才回。
            let reacted = waited && result.delivery.as_deref() != Some("written_to_pty");
            Ok(if result.submit_confirmed.unwrap_or(reacted) {
                Delivery::Confirmed
            } else {
                Delivery::Sent
            })
        }
        ServerMessage::ErrorMessage(error)
            if error.may_have_reached_herdr.is_none() && matches!(error.herdr_code.as_deref(), Some("timeout" | "agent_prompt_stalled")) =>
        {
            Ok(Delivery::Sent)
        }
        ServerMessage::ErrorMessage(error) => Err(Error::of_change(&error, |error| {
            if Error::leaves_doubt(error) {
                Error::OutcomeUnknown
            } else if message.is_first {
                Error::reason(error)
            } else {
                Error::of_host(error)
            }
        })),
        _ => Err(Error::OutcomeUnknown),
    }
}

/// Agent 內建的指令(`/指令`)與直接執行的指令(`!`)不一定讓 Agent 開始工作,等不到反應也正常。
fn expects_reaction(text: &str) -> bool {
    let command = text.split_whitespace().next().unwrap_or_default();
    !(text.starts_with('!') || command.starts_with('/') && !command[1..].contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_not_expected_to_start_the_agent_but_paths_are_text() {
        for (text, expected) in [
            ("繼續", true),
            ("/compact", false),
            ("/model opus", false),
            ("!ls", false),
            ("/usr/bin 是什麼", true),
            ("", true),
        ] {
            assert_eq!(expects_reaction(text), expected, "{text}");
        }
    }
}

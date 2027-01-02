//! 送訊息給 Agent。每一則帶自己的識別碼,重送時主機不會再做一次。

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use purrdr_protocol::{AgentActionOutcome, AgentPrompt, AgentStatus, ClientMessage, PromptWait, ServerMessage};
use purrdr_relay_wire::idempotency::{MAXIMUM_KEY_LENGTH, RETENTION};
use serde::{Deserialize, Serialize};

use crate::attachments::Attachment;
use crate::capability::Capability;
use crate::chats::Chat;
use crate::error::Error;
use crate::host::Host;
use crate::new_chat::ReadyAgent;
use crate::other_sources::{Ability, OtherChat};

/// 主機等 Agent 反應的時間。
const REACTION_WAIT_MS: i64 = 8000;
/// 等結果的上限,包括主機等反應與途中重新連線。
const SEND_TIMEOUT: Duration = Duration::from_secs(45);

/// 主機記得識別碼的時間,留一小時給傳送與兩邊時鐘的誤差。
const SAFE_TO_RESEND: Duration = Duration::from_secs(RETENTION.as_secs() - 60 * 60);

/// 要送的一則訊息。建立後 23 小時內同一則可以放心再送,之後是 [`Error::MessageExpired`];改了內容就是新的一則。
#[derive(Clone)]
pub struct OutgoingMessage {
    pane: String,
    text: String,
    expected_session: Option<String>,
    key: String,
    recipient: Recipient,
    created_at: SystemTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Recipient {
    Chat,
    /// 剛啟動、還沒出現在列表上的 Agent。
    NewAgent,
    OtherChat,
}

/// 主機收下了這則訊息,並交給 Agent 所在的工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Agent 有反應。
    Confirmed,
    /// 交給 Agent 或它所在的工具了,但主機沒看到反應。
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
            recipient: Recipient::Chat,
            created_at: SystemTime::now(),
        })
    }

    /// 給 herdr 以外的聊天;沒有 [`Ability::Send`] 時是 [`Error::ActionUnsupported`]。
    pub fn to_other(chat: &OtherChat, text: impl Into<String>) -> Result<Self, Error> {
        OutgoingMessage::to_other_chat(chat, Ability::Send, text.into())
    }

    /// 以 `chat` 在它的群組([`OtherChat::group`])發言,整個群組都看得到;沒有 [`Ability::PostToGroup`] 時是 [`Error::ActionUnsupported`]。
    pub fn to_group_of(chat: &OtherChat, text: impl Into<String>) -> Result<Self, Error> {
        OutgoingMessage::to_other_chat(chat, Ability::PostToGroup, text.into())
    }

    fn to_other_chat(chat: &OtherChat, needs: Ability, text: String) -> Result<Self, Error> {
        chat.require(needs)?;
        Ok(OutgoingMessage {
            pane: chat.id.0.clone(),
            text,
            expected_session: chat.session.clone(),
            key: new_key()?,
            recipient: Recipient::OtherChat,
            created_at: SystemTime::now(),
        })
    }

    /// 給剛啟動的 Agent 的第一則訊息;它的對話這時還沒出現在聊天列表。
    pub fn first(agent: &ReadyAgent, text: impl Into<String>) -> Result<Self, Error> {
        Ok(OutgoingMessage {
            pane: agent.pane().0.clone(),
            text: text.into(),
            expected_session: None,
            key: new_key()?,
            recipient: Recipient::NewAgent,
            created_at: SystemTime::now(),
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

    /// 還不確定送達時存起來的內容,含訊息原文;送出之前就存,途中關掉才還原得回來。
    pub fn to_saved_string(&self) -> String {
        let created_at = self.created_at.duration_since(UNIX_EPOCH).unwrap_or_default();
        serde_json::json!(Saved {
            version: SAVED_VERSION,
            pane: self.pane.clone(),
            text: self.text.clone(),
            expected_session: self.expected_session.clone(),
            key: self.key.clone(),
            recipient: self.recipient,
            created_at: created_at.as_secs(),
        })
        .to_string()
    }

    /// 讀回 [`Self::to_saved_string`] 的內容,是同一則訊息,以同一份憑證在同一台主機再送時 Agent 不會收到兩次;重新配對後主機不認得。讀不懂時是空的。
    pub fn from_saved_string(text: &str) -> Option<Self> {
        let saved: Saved = serde_json::from_str(text).ok()?;
        let is_known = saved.version == SAVED_VERSION && (1..=MAXIMUM_KEY_LENGTH).contains(&saved.key.len());
        is_known.then_some(OutgoingMessage {
            pane: saved.pane,
            text: saved.text,
            expected_session: saved.expected_session,
            key: saved.key,
            recipient: saved.recipient,
            created_at: UNIX_EPOCH.checked_add(Duration::from_secs(saved.created_at))?,
        })
    }

    /// 主機還記得這則訊息的識別碼;時鐘往前或往後調過太多就說不準,當成不記得。
    fn is_remembered(&self) -> bool {
        let now = SystemTime::now();
        let apart = now.duration_since(self.created_at).unwrap_or_else(|ahead| ahead.duration());
        apart < SAFE_TO_RESEND
    }
}

/// 存起來的樣子;`version` 不認得就當成沒有。
#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    pane: String,
    text: String,
    expected_session: Option<String>,
    key: String,
    recipient: Recipient,
    created_at: u64,
}

const SAVED_VERSION: u32 = 1;

/// 重送時讓主機認得是同一件事的識別碼。
pub(crate) fn new_key() -> Result<String, Error> {
    let mut key = [0; 16];
    getrandom::fill(&mut key).map_err(|_| Error::ConnectionFailed)?;
    Ok(key.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) async fn send(host: &Host, message: &OutgoingMessage) -> Result<Delivery, Error> {
    host.may_write()?;
    if !message.is_remembered() {
        return Err(Error::MessageExpired);
    }
    let is_other_chat = message.recipient == Recipient::OtherChat;
    if is_other_chat {
        host.require(Capability::OtherSources)?;
    }
    let waited = !is_other_chat && expects_reaction(&message.text);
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
            attachments: None,
        })
    };
    match host.ask(SEND_TIMEOUT, &Arc::default(), prompt).await? {
        ServerMessage::AgentPromptResult(result) if is_other_chat => match result.outcome {
            Some(AgentActionOutcome::Confirmed) => Ok(Delivery::Confirmed),
            Some(AgentActionOutcome::Accepted) => Ok(Delivery::Sent),
            Some(AgentActionOutcome::Unproven | AgentActionOutcome::Unrecognized) | None => Err(Error::OutcomeUnknown),
        },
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
            } else if message.recipient == Recipient::NewAgent {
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

    fn message(recipient: Recipient) -> OutgoingMessage {
        OutgoingMessage {
            pane: "w1:p1".to_owned(),
            text: "下一步\n\"第二行\"".to_owned(),
            expected_session: None,
            key: new_key().unwrap(),
            recipient,
            created_at: SystemTime::now(),
        }
    }

    #[test]
    fn a_saved_message_comes_back_the_same_whoever_it_is_for() {
        for recipient in [Recipient::Chat, Recipient::NewAgent, Recipient::OtherChat] {
            for expected_session in [None, Some("s".to_owned())] {
                let message = OutgoingMessage {
                    expected_session,
                    ..message(recipient)
                };
                let restored = OutgoingMessage::from_saved_string(&message.to_saved_string()).unwrap();
                assert_eq!(
                    (restored.key, restored.recipient, restored.pane, restored.text, restored.expected_session),
                    (message.key, message.recipient, message.pane, message.text, message.expected_session)
                );
            }
        }
    }

    #[test]
    fn what_cannot_be_read_back_is_not_guessed() {
        let saved: serde_json::Value = serde_json::from_str(&message(Recipient::Chat).to_saved_string()).unwrap();
        let with = |field: &str, value: serde_json::Value| {
            let mut changed = saved.clone();
            changed[field] = value;
            changed.to_string()
        };
        let unreadable = [
            String::new(),
            "{}".to_owned(),
            with("version", 2.into()),
            with("recipient", "someone_new".into()),
            with("key", "".into()),
            with("key", serde_json::Value::Null),
        ];
        for text in unreadable {
            assert!(OutgoingMessage::from_saved_string(&text).is_none(), "{text}");
        }
    }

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

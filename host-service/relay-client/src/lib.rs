//! 經中繼連到主機的 client:以配對連結完成純中繼配對,再以拿到的憑證連線,看聊天與對話、送訊息、停止 Agent、回答核准與提問、使用終端機(ADR-0030、ADR-0032)。
//! 不依賴任何介面框架,也不存憑證;要在 tokio runtime 裡使用。

mod agent_names;
mod capability;
mod chats;
mod connection;
mod connector;
mod conversation;
mod error;
mod grants;
mod handshake;
mod host;
mod message;
mod pairing;
mod previews;
mod requests;
mod resume;
mod secure_wire;
mod send;
mod status;
mod stop;
mod terminal;

use std::sync::Arc;

use purrdr_relay_wire::pairing_wire::parse_pair_link;

pub use capability::Capability;
pub use chats::{Chat, ChatId, ChatStatus, ChatUpdates, LastMessage, TabId};
pub use connection::Connection;
pub use conversation::{Conversation, ConversationChange, ConversationId};
pub use error::Error;
pub use grants::{Grant, Grants, Lasts};
pub use message::{FileAction, Message, Part, Role};
pub use pairing::{Credentials, Pairing, Stage};
pub use requests::{
    AgentRequest, AnswerOutcome, Approval, ApprovalOption, CloseReason, Decision, OnScreen, OptionEffect, Preview, PreviewKind, Question, QuestionOption,
    QuestionReply, Questions, Reply, RequestChange, RequestContent, RequestId, Requests,
};
pub use send::{Delivery, OutgoingMessage};
pub use status::{ConnectionStatus, ConnectionStatuses};
pub use stop::{StopOutcome, StopReport};
pub use terminal::{Scroll, ScrollDirection, ScrollSource, Terminal, TerminalEnd, TerminalEvent, TerminalSize};

/// 換掉對外連線的測試接點,不在正式建置裡。
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::connector::{BoxFuture, Connector, Dial, DialError, Incoming, Wire};
}

pub struct Client {
    connector: Arc<dyn connector::Connector>,
}

impl Default for Client {
    fn default() -> Self {
        Client::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Client {
            connector: Arc::new(connector::WebSocketConnector::default()),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_connector(connector: Arc<dyn connector::Connector>) -> Self {
        Client { connector }
    }

    /// 以主機 `purrdr pair` 的配對連結開始配對;連結格式不對立刻回錯誤,其餘結果由 [`Pairing::next`] 依序回報。
    /// `device_name` 是主機端看到的裝置名稱。
    pub fn pair(&self, link: &str, device_name: &str) -> Result<Pairing, Error> {
        let invitation = parse_pair_link(link).ok_or(Error::InvalidLink)?;
        Ok(Pairing::start(self.connector.clone(), invitation, device_name.to_owned()))
    }

    /// 以核准後拿到的憑證連上主機;放掉回傳的 future 就取消。第一次連不上直接回錯誤,連上之後斷線才會自動恢復。
    pub async fn connect(&self, credentials: &Credentials) -> Result<Connection, Error> {
        Connection::open(self.connector.clone(), credentials.clone()).await
    }

    /// 沒有連線時移除這台裝置;同 [`Connection::revoke`],期限內連不上會再試。
    pub async fn revoke(&self, credentials: &Credentials) -> Result<(), Error> {
        let route = resume::Route {
            connector: self.connector.clone(),
            credentials: credentials.clone(),
        };
        connection::revoke(route, Arc::default()).await
    }
}

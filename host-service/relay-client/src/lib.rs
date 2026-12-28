//! 連到主機的 client:以配對連結完成純中繼配對,或直接加入這台電腦的主機服務,再以拿到的憑證連線,看聊天與對話、送訊息、停止 Agent、回答核准與提問、使用終端機(ADR-0030、ADR-0032)。
//! 不依賴任何介面框架,也不存憑證;要在 tokio runtime 裡使用。

mod agent_names;
mod capability;
mod chats;
mod connection;
mod connector;
mod conversation;
mod credentials;
mod direct;
mod error;
mod grants;
mod handshake;
mod host;
mod host_program;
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
mod this_computer;

use std::sync::Arc;

use purrdr_relay_wire::pairing_wire::parse_pair_link;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

pub use capability::Capability;
pub use chats::{Chat, ChatId, ChatStatus, ChatUpdates, LastMessage, TabId};
pub use connection::Connection;
pub use conversation::{Conversation, ConversationChange, ConversationId};
pub use credentials::{ConnectionMethod, Credentials};
pub use error::Error;
pub use grants::{Grant, Grants, Lasts};
pub use message::{FileAction, Message, Part, Role};
pub use pairing::{Pairing, Stage};
pub use requests::{
    AgentRequest, AnswerOutcome, Approval, ApprovalOption, CloseReason, Decision, OnScreen, OptionEffect, Preview, PreviewKind, Question, QuestionOption,
    QuestionReply, Questions, Reply, RequestChange, RequestContent, RequestId, Requests,
};
pub use send::{Delivery, OutgoingMessage};
pub use status::{ConnectionStatus, ConnectionStatuses};
pub use stop::{StopOutcome, StopReport};
pub use terminal::{Scroll, ScrollDirection, ScrollSource, Terminal, TerminalEnd, TerminalEvent, TerminalSize};
pub use this_computer::{HostInstallation, ThisComputer};

/// 換掉對外連線的測試接點,不在正式建置裡。
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::connector::{BoxFuture, Connector, Dial, DialError, Incoming, Place, Wire};
}

/// 加入成功但還沒交給呼叫端的憑證;沒有人收下就把裝置移除。
struct Unclaimed {
    route: Option<resume::Route>,
    runtime: Handle,
}

impl Unclaimed {
    fn claim(mut self) -> Option<Credentials> {
        self.route.take().map(|route| route.credentials)
    }
}

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let Some(route) = self.route.take() {
            self.runtime.spawn(connection::revoke(route, Arc::default()));
        }
    }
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
        Client::over(HostInstallation::in_home())
    }

    /// 同 [`Client::new`],但這台電腦的主機服務不在平常的位置。
    pub fn with_installation(installation: HostInstallation) -> Self {
        Client::over(Some(installation))
    }

    fn over(installation: Option<HostInstallation>) -> Self {
        Client {
            connector: Arc::new(connector::WebSocketConnector::new(installation)),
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

    /// 這台電腦上有沒有可以加入的主機服務。
    pub async fn this_computer(&self) -> ThisComputer {
        self.connector.this_computer().await
    }

    /// 加入這台電腦的主機服務;能登入這台電腦的人就能加入,不必另外核准。`device_name` 是主機端看到的裝置名稱。
    /// 途中放掉回傳的 future 時,已經加入的會自動移除。
    pub async fn join_this_computer(&self, device_name: &str) -> Result<Credentials, Error> {
        self.join(connector::Place::ThisComputer, device_name.to_owned()).await
    }

    async fn join(&self, place: connector::Place, device_name: String) -> Result<Credentials, Error> {
        let connector = self.connector.clone();
        let runtime = Handle::current();
        let (answer, answered) = oneshot::channel();
        tokio::spawn(async move {
            let joined = connector.join(place.clone(), device_name).await;
            let _ = answer.send(joined.map(|device_token| Unclaimed {
                route: Some(resume::Route {
                    connector,
                    credentials: Credentials::direct(place, device_token),
                }),
                runtime,
            }));
        });
        answered.await.unwrap_or(Err(Error::ConnectionFailed))?.claim().ok_or(Error::ConnectionFailed)
    }

    /// 以加入時拿到的憑證連上主機;放掉回傳的 future 就取消。第一次連不上直接回錯誤,連上之後斷線才會自動恢復。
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

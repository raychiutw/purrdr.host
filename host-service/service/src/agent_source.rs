//! Agent 來源的 interface(ADR-0042):主機服務從哪個工具取得 Agent 對話。規則見 ADR,每個 adapter 都要通過
//! `tests/agent_source_contract.rs`。

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use crate::protocol::{AgentCapability, AgentSession, AgentStatus, ConversationPage, TranscriptStreamEnd};
use crate::transcript::TranscriptFailure;

pub trait AgentSource: Send + Sync + std::fmt::Debug {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn watch(&self) -> BoxStream<'static, SourceChange>;
    fn read(&self, conversation: &str, request: ReadRequest) -> BoxFuture<'static, Result<Reading, SourceFailure>>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum SourceChange {
    NotConfigured,
    Unavailable(Unavailable),
    /// 完整清單,取代先前的;來源可用。
    Listed(Vec<SourceSession>),
    /// 新增或更新一段對話。
    Changed(Box<SourceSession>),
    Removed {
        key: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    NotRunning,
    ReconnectRequired,
    UnsupportedVersion,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceSession {
    /// 這個來源內唯一且穩定。
    pub key: String,
    /// 交給 [`AgentSource::read`] 的值;同一個 `key` 換了一段對話時要換。
    pub conversation: Option<String>,
    pub agent: Option<String>,
    pub status: AgentStatus,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub session: Option<AgentSession>,
    pub capabilities: Vec<AgentCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest {
    pub at: ReadAt,
    pub limit: usize,
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadAt {
    Latest,
    /// 從 `page.cursor` 接著讀;游標失效時回 `reset` 的快照。
    After(String),
    /// 從 `page.older_cursor` 往前一頁。
    Before(String),
}

pub struct Reading {
    pub page: ConversationPage,
    /// `page` 之後的變化,drop 就停止追蹤。`Before` 的不會被讀取。
    pub updates: BoxStream<'static, ConversationChange>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConversationChange {
    Page(Box<ConversationPage>),
    Ended(TranscriptStreamEnd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFailure {
    Unavailable,
    Conversation(TranscriptFailure),
}

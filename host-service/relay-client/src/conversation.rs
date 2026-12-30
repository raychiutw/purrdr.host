//! 一個對話:先給最近的內容,之後推送新的,往前翻用分頁(ADR-0024)。

use purrdr_protocol::{
    AgentSession, ClientMessage, ConversationClose, ConversationOlder, ConversationOpen, ConversationOpenResult, ConversationPage, ConversationProgress,
    ConversationSubagent, ErrorCode, ServerMessage, SessionReference, TranscriptLocate, TranscriptLocateResult,
};
use tokio::sync::{mpsc, watch};

use crate::capability::Capability;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet, Stream};
use crate::message::{Message, messages};
use crate::suggestions::Suggestions;
use crate::todos::{TodoUpdates, Todos};

/// 一頁最多幾則訊息。
const PAGE: i64 = 200;

/// 一個對話;內容不透明,只用來開啟它與比對是不是同一個。[`OtherChat`](crate::OtherChat) 的只在拿到它的那條連線有效。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConversationId(Identity);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Identity {
    Session {
        kind: String,
        value: String,
    },
    /// 主機給這條連線的參照,不解讀。
    Reference(String),
    /// `parent` 裡的一次呼叫交代的 Agent。
    Subagent {
        parent: Box<ConversationId>,
        call: String,
    },
}

impl ConversationId {
    /// 這個對話裡的一次 [`Part::Delegation`](crate::Part::Delegation) 交代的 Agent 自己的對話,`call` 是那次呼叫;和一般對話一樣用 [`Connection::conversation`](crate::Connection::conversation) 讀。
    pub fn of_agent_called_by(&self, call: &str) -> Self {
        ConversationId(Identity::Subagent {
            parent: Box::new(self.clone()),
            call: call.to_owned(),
        })
    }

    fn is_subagent(&self) -> bool {
        matches!(self.0, Identity::Subagent { .. })
    }

    pub(crate) fn of(session: &AgentSession) -> Self {
        ConversationId(Identity::Session {
            kind: session.kind.clone(),
            value: session.value.clone(),
        })
    }

    /// 其他來源的對話,不是 herdr 的。
    pub(crate) fn is_reference(&self) -> bool {
        matches!(self.0, Identity::Reference(_))
    }

    pub(crate) fn of_reference(reference: String) -> Self {
        ConversationId(Identity::Reference(reference))
    }

    /// Agent 的 session;其他來源的沒有。
    pub(crate) fn session(&self) -> Option<&str> {
        match &self.0 {
            Identity::Session { value, .. } => Some(value),
            Identity::Reference(_) | Identity::Subagent { .. } => None,
        }
    }
}

/// 要讀的對話在主機上是哪一個。
#[derive(Clone)]
pub(crate) enum Located {
    Path(String),
    Reference(String),
}

impl Located {
    pub(crate) fn path(&self) -> Option<String> {
        match self {
            Located::Path(path) => Some(path.clone()),
            Located::Reference(_) => None,
        }
    }

    pub(crate) fn reference(&self) -> Option<String> {
        match self {
            Located::Path(_) => None,
            Located::Reference(reference) => Some(reference.clone()),
        }
    }
}

/// 對話內容的變化。訊息都由舊到新。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationChange {
    /// 丟掉手上所有的訊息,換成這些。
    Replaced { messages: Vec<Message>, has_older: bool },
    /// 手上已經有同一個 [`Message::id`] 的就換成這一則(例如還在寫的回覆),其他的接在最後面。先前說過暫時讀不到時,空的表示又跟上了、沒有漏掉的。
    Newer(Vec<Message>),
    /// 接在最前面。
    Older { messages: Vec<Message>, has_older: bool },
}

/// 開著的對話。放掉就關閉。
pub struct Conversation {
    changes: Feed<ConversationChange>,
    older: mpsc::Sender<()>,
    host: Host,
    id: ConversationId,
    suggestion: watch::Receiver<Option<String>>,
    todos: watch::Receiver<Option<Todos>>,
}

impl Conversation {
    pub(crate) fn start(host: Host, id: ConversationId) -> Self {
        let (older, older_wanted) = mpsc::channel(1);
        let (told, suggestion) = watch::channel(None);
        let (listed, todos) = watch::channel(None);
        let reader = Reader {
            id: id.clone(),
            cursor: None,
            older_cursor: None,
            older_wanted,
            loads_older: false,
            suggestion: told,
            todos: listed,
        };
        Conversation {
            changes: Feed::start(host.clone(), reader),
            older,
            host,
            id,
            suggestion,
            todos,
        }
    }

    /// 下一個變化:先是最近的內容,之後照發生的順序。錯誤表示暫時讀不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<ConversationChange, Error>> {
        self.changes.next().await
    }

    /// 往前讀一頁,結果由 [`Conversation::next`] 給。讀到之前再要不會多讀;已經到開頭就不做事。
    pub fn load_older(&self) {
        let _ = self.older.try_send(());
    }

    /// Agent 建議使用者說的下一句。取得它不會送出任何內容。herdr 的聊天要讀終端機畫面,拿著 [`Suggestions`] 的期間才讀,不需要就放掉。
    pub fn suggestions(&self) -> Suggestions {
        Suggestions::start(&self.host, &self.id, self.suggestion.clone())
    }

    /// Agent 的待辦,跟著對話更新。對話的內容也要一直取走,不然待辦會跟著停住。
    pub fn todos(&self) -> TodoUpdates {
        TodoUpdates::of(self.todos.clone())
    }
}

struct Reader {
    id: ConversationId,
    /// 讀到哪裡;主機產生的,原樣帶回。
    cursor: Option<String>,
    older_cursor: Option<String>,
    older_wanted: mpsc::Receiver<()>,
    loads_older: bool,
    /// 主機推送的建議提示詞。
    suggestion: watch::Sender<Option<String>>,
    /// 還沒讀到對話之前是空的。
    todos: watch::Sender<Option<Todos>>,
}

impl Follow for Reader {
    type Update = ConversationChange;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<ConversationChange>) -> Result<(), Error> {
        let result = self.read_along(host, outlet).await;
        self.suggest(None);
        if result == Err(Error::ConversationUnavailable) {
            self.todos.send_replace(Some(Todos::NotProvided));
            self.cursor = None;
        }
        result
    }
}

impl Reader {
    fn suggest(&self, suggestion: Option<String>) {
        self.suggestion.send_if_modified(|told| {
            let is_new = *told != suggestion;
            *told = suggestion;
            is_new
        });
    }

    /// 增量沒帶清單就是沒變,除非主機說說不準了;重新開始時只算這一頁說的。
    fn list_todos(&self, page: &mut ConversationPage) {
        let progress = page.progress.take();
        let now = match &*self.todos.borrow() {
            Some(before) if !page.reset => before.after(progress),
            _ => Some(Todos::of(progress)),
        };
        if now.is_some() {
            self.todos.send_replace(now);
        }
    }

    async fn read_along(&mut self, host: &Host, outlet: &mut Outlet<ConversationChange>) -> Result<(), Error> {
        host.require(Capability::Conversations)?;
        let place = locate(host, &self.id).await?;
        let (opened, mut updates) = open(host, &place, PAGE, self.cursor.clone()).await?;
        self.show(opened.page, outlet).await;
        if outlet.is_in_trouble() {
            outlet.publish(ConversationChange::Newer(Vec::new())).await;
        }
        if opened.ended.is_some() {
            return Ok(());
        }
        loop {
            if self.loads_older {
                if !self.show_older(host, &place, outlet).await? {
                    return Ok(());
                }
                self.loads_older = false;
            }
            tokio::select! {
                update = updates.next() => match update {
                    Some(ServerMessage::ConversationUpdate(update)) => {
                        self.show(update.page, outlet).await;
                        if update.ended.is_some() {
                            return Ok(());
                        }
                    }
                    Some(_) => {}
                    None => return Ok(()),
                },
                Some(()) = self.older_wanted.recv() => self.loads_older = true,
            }
        }
    }
}

/// 要讀 herdr 的對話之前,每條連線都得先問過一次紀錄在哪裡。
pub(crate) async fn locate(host: &Host, id: &ConversationId) -> Result<Located, Error> {
    let mut calls = Vec::new();
    let mut root = id;
    while let Identity::Subagent { parent, call } = &root.0 {
        calls.push(call);
        root = parent;
    }
    if let (Identity::Reference(reference), []) = (&root.0, &calls[..]) {
        return Ok(Located::Reference(reference.clone()));
    }
    let mut path = locate_record(host, root).await?.path;
    for call in calls.into_iter().rev() {
        path = locate_subagent(host, path, call).await?;
    }
    Ok(Located::Path(path))
}

/// 對話紀錄的路徑;其他來源的對話沒有。
pub(crate) async fn locate_path(host: &Host, id: &ConversationId) -> Result<String, Error> {
    match locate(host, id).await? {
        Located::Path(path) => Ok(path),
        Located::Reference(_) => Err(Error::ConversationUnavailable),
    }
}

async fn locate_subagent(host: &Host, parent: String, call: &str) -> Result<String, Error> {
    let locate = |request_id| {
        ClientMessage::ConversationSubagent(ConversationSubagent {
            request_id,
            path: parent,
            call_id: call.to_owned(),
            agent_id: None,
            known_checksum: None,
        })
    };
    match host.request(locate).await? {
        ServerMessage::ConversationSubagentResult(located) => located.subagent_path.ok_or(Error::ConversationUnavailable),
        ServerMessage::ErrorMessage(error) if error.code == ErrorCode::InvalidMessage => Err(Error::ConversationUnavailable),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

/// herdr 的對話的紀錄檔;其他來源的沒有。
pub(crate) async fn locate_record(host: &Host, id: &ConversationId) -> Result<TranscriptLocateResult, Error> {
    let Identity::Session { kind, value } = &id.0 else {
        return Err(Error::ConversationUnavailable);
    };
    let session = SessionReference {
        kind: kind.clone(),
        value: value.clone(),
    };
    let locate = |request_id| {
        ClientMessage::TranscriptLocate(TranscriptLocate {
            request_id,
            session,
            header: false,
        })
    };
    match host.request(locate).await? {
        ServerMessage::TranscriptLocateResult(located) => Ok(located),
        ServerMessage::ErrorMessage(error) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

async fn open(host: &Host, place: &Located, limit: i64, cursor: Option<String>) -> Result<(ConversationOpenResult, Stream), Error> {
    let open = |request_id, stream_id| {
        ClientMessage::ConversationOpen(ConversationOpen {
            request_id,
            stream_id,
            path: place.path(),
            conversation: place.reference(),
            limit,
            max_bytes: None,
            cursor,
            live: None,
        })
    };
    let close = |request_id, stream_id| ClientMessage::ConversationClose(ConversationClose { request_id, stream_id });
    match host.open(open, close).await? {
        (ServerMessage::ConversationOpenResult(opened), updates) => Ok((opened, updates)),
        (ServerMessage::ErrorMessage(error), _) => Err(Error::of_host(&error)),
        _ => Err(Error::ConnectionFailed),
    }
}

/// 對話現在的進度;只看一次,不跟著它。
pub(crate) async fn progress(host: &Host, id: &ConversationId) -> Result<Option<ConversationProgress>, Error> {
    let (opened, _) = open(host, &locate(host, id).await?, 1, None).await?;
    if opened.ended.is_some() {
        return Err(Error::ConversationUnavailable);
    }
    Ok(opened.page.progress)
}

impl Reader {
    async fn show(&mut self, mut page: ConversationPage, outlet: &mut Outlet<ConversationChange>) {
        self.list_todos(&mut page);
        let messages = messages(&page.messages, self.id.is_subagent());
        if page.reset || page.suggestion.is_some() {
            self.suggest(page.suggestion.and_then(|suggestion| suggestion.text).filter(|text| !text.is_empty()));
        }
        if page.cursor.is_some() {
            self.cursor = page.cursor;
        }
        if page.reset {
            self.older_cursor = page.older_cursor;
            let has_older = self.older_cursor.is_some();
            outlet.publish(ConversationChange::Replaced { messages, has_older }).await;
        } else if !messages.is_empty() {
            outlet.publish(ConversationChange::Newer(messages)).await;
        }
    }

    /// 往前讀一頁;主機不再接受游標時回 `false`,要重新開啟。
    async fn show_older(&mut self, host: &Host, place: &Located, outlet: &mut Outlet<ConversationChange>) -> Result<bool, Error> {
        let Some(cursor) = self.older_cursor.clone() else { return Ok(true) };
        let older = |request_id| {
            ClientMessage::ConversationOlder(ConversationOlder {
                request_id,
                path: place.path(),
                conversation: place.reference(),
                cursor,
                limit: PAGE,
                max_bytes: None,
            })
        };
        let page = match host.request(older).await? {
            ServerMessage::ConversationOlderResult(older) => older.page,
            ServerMessage::ErrorMessage(error) => return Err(Error::of_host(&error)),
            _ => return Err(Error::ConnectionFailed),
        };
        if page.reset {
            self.cursor = None;
            self.loads_older = false;
            return Ok(false);
        }
        self.older_cursor = page.older_cursor;
        let has_older = self.older_cursor.is_some();
        let messages = messages(&page.messages, self.id.is_subagent());
        outlet.publish(ConversationChange::Older { messages, has_older }).await;
        Ok(true)
    }
}

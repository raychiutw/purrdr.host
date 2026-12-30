//! Agent 在對話裡列的待辦;主機跟著對話的進度送來,有變才送整份。

use purrdr_protocol::{ConversationProgress, ConversationTodo};
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Todos {
    /// 主機沒有提供這段對話的待辦(其他來源的對話),不代表 Agent 沒有列。
    NotProvided,
    /// 主機讀過的範圍裡 Agent 沒有列過待辦;不會列待辦的 Agent 也是這個。
    NoneYet,
    /// 最新的整份清單,照 Agent 的順序;空的是全部清掉了。
    Listed(Vec<Todo>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Todo {
    /// 原文,可能有控制字元。
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    /// 較新版本才有的狀態。
    Unknown,
}

impl From<ConversationTodo> for Todo {
    fn from(todo: ConversationTodo) -> Self {
        Todo {
            text: todo.text,
            status: match todo.status.as_str() {
                "pending" => TodoStatus::Pending,
                "in_progress" => TodoStatus::InProgress,
                "completed" => TodoStatus::Completed,
                _ => TodoStatus::Unknown,
            },
        }
    }
}

impl Todos {
    /// 主機這次說的清單;沒說是空的。
    pub(crate) fn of(progress: Option<ConversationProgress>) -> Option<Self> {
        let todos = progress?.todos?;
        Some(Todos::Listed(todos.into_iter().map(Todo::from).collect()))
    }
}

/// 一個對話的待辦。
pub struct TodoUpdates {
    now: watch::Receiver<Option<Todos>>,
    shown: Option<Todos>,
}

impl TodoUpdates {
    pub(crate) fn of(now: watch::Receiver<Option<Todos>>) -> Self {
        TodoUpdates { now, shown: None }
    }

    /// 先是現在的,之後有變才再給,中間來不及看的略過;對話還沒讀到之前會等。
    /// 暫時讀不到時和訊息一樣停在上一次的,重新讀到後換成主機現在說的。`None` 是連線不在了,或 [`Conversation`](crate::Conversation) 已經放掉。可以取消。
    pub async fn next(&mut self) -> Option<Todos> {
        let shown = self.shown.clone();
        let now = self.now.wait_for(|now| now.is_some() && *now != shown).await.ok()?.clone();
        self.shown.clone_from(&now);
        now
    }
}

//! Agent 在對話裡列的待辦;主機跟著對話的進度送來,有變才送整份。

use purrdr_protocol::{ConversationProgress, ConversationTodo};
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Todos {
    /// 主機沒有提供,不代表 Agent 沒有列:主機太舊、看不出這段對話有沒有列,或對話讀不到。
    /// 主機認得 Claude Code 的 Task 工具與 `TodoWrite`、Codex 的 `update_plan`。這些工具不一定有開:Claude Code 較新的模型與 Codex 預設都沒有。Task 工具只記改了什麼,主機沒讀到全部時不給清單;Codex 包在程式裡的呼叫看不到。
    NotProvided,
    /// Agent 還沒列過;主機從頭讀過才會這樣說。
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
    /// 這個版本不認得的。主機目前把 Agent 給的陌生狀態當成 [`TodoStatus::Pending`]。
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
    /// 主機在快照裡說的。
    pub(crate) fn of(progress: Option<ConversationProgress>) -> Self {
        Todos::NotProvided.after(progress).unwrap_or(Todos::NotProvided)
    }

    /// 增量之後變成什麼;沒變是空的。
    pub(crate) fn after(&self, progress: Option<ConversationProgress>) -> Option<Self> {
        let progress = progress?;
        let now = match (progress.todos, progress.todos_known) {
            (Some(todos), _) => Todos::Listed(todos.into_iter().map(Todo::from).collect()),
            (None, Some(false)) => Todos::NotProvided,
            (None, _) if matches!(self, Todos::Listed(_)) => return None,
            (None, Some(true)) => Todos::NoneYet,
            (None, None) => Todos::NotProvided,
        };
        (now != *self).then_some(now)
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
    /// 暫時讀不到時和訊息一樣停在上一次的,重新讀到後換成主機現在說的;主機說對話讀不到了就是 [`Todos::NotProvided`]。`None` 是連線不在了,或 [`Conversation`](crate::Conversation) 已經放掉。可以取消。
    pub async fn next(&mut self) -> Option<Todos> {
        let shown = self.shown.clone();
        let now = self.now.wait_for(|now| now.is_some() && *now != shown).await.ok()?.clone();
        self.shown.clone_from(&now);
        now
    }
}

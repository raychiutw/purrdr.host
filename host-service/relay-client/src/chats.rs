//! 主機上的聊天列表。一筆聊天是一個有 Agent 的 Tab,狀態取它的第一個 Agent(與 app 相同)。

use std::collections::HashSet;

use purrdr_protocol::{AgentStatus, AgentsListResult};

/// 一筆聊天。文字都是一行,已去掉控制字元,可以直接印到終端機。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    /// Tab 名稱;沒有名稱時是 Workspace 名稱。
    pub name: String,
    pub workspace: String,
    pub status: ChatStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatStatus {
    /// Agent 停下來等使用者回答或核准。
    NeedsYou,
    Working,
    Done,
    Idle,
    /// 主機讀不出狀態,或是較新版本才有的狀態。
    Unknown,
}

/// 依主機回報的順序。
pub(crate) fn chats(result: AgentsListResult) -> Vec<Chat> {
    let tabs = result.tabs.unwrap_or_default();
    let mut listed = HashSet::new();
    result
        .agents
        .iter()
        .filter(|agent| listed.insert(agent.tab_id.as_str()))
        .map(|agent| {
            let tab = tabs.iter().find(|tab| tab.tab_id == agent.tab_id);
            let workspace = result.workspaces.iter().find(|workspace| workspace.workspace_id == agent.workspace_id);
            let workspace = workspace.map(|workspace| printable(&workspace.label)).unwrap_or_default();
            let name = tab.map(|tab| printable(&tab.label)).filter(|name| !name.is_empty());
            Chat {
                name: name.unwrap_or_else(|| workspace.clone()),
                workspace,
                status: match agent.status {
                    AgentStatus::Blocked => ChatStatus::NeedsYou,
                    AgentStatus::Working => ChatStatus::Working,
                    AgentStatus::Done => ChatStatus::Done,
                    AgentStatus::Idle => ChatStatus::Idle,
                    AgentStatus::Unknown | AgentStatus::Unrecognized => ChatStatus::Unknown,
                },
            }
        })
        .collect()
}

/// 去掉控制字元、換行與會改變文字顯示方向的字元。
fn printable(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|character| {
            !character.is_control() && !matches!(character, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    kept.trim().to_owned()
}
